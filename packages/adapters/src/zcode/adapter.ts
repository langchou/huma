import { Database } from "bun:sqlite";
import { randomUUID } from "node:crypto";
import {
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  realpathSync,
  renameSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { homedir, tmpdir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";
import {
  type AppendTurnInput,
  type HistoricalSessionSnapshot,
  isMacOsTccProtectedPath,
  materializeHandoffBundle,
  type TokenUsage,
  type ToolCall,
  type TurnStatus,
} from "@huma/core";
import type {
  ExportedHarnessSession,
  ExportSessionOptions,
  HarnessAdapter,
  HarnessDetectionResult,
  ListSessionsFilter,
  RawHarnessSessionSummary,
  RestoreSessionOptions,
  RestoreSessionResult,
} from "../types.ts";

export interface ZcodeAdapterOptions {
  homeDir?: string;
  zcodeDir?: string;
  env?: Record<string, string | undefined>;
}

interface RawZcodeSessionRow {
  id: string;
  project_id: string;
  workspace_id: string | null;
  parent_id: string | null;
  slug: string;
  directory: string;
  path: string | null;
  title: string;
  version: string;
  time_created: number;
  time_updated: number;
  time_archived: number | null;
  task_type: string | null;
}

interface RawZcodeMessageRow {
  id: string;
  session_id: string;
  time_created: number;
  time_updated: number;
  data: string;
  sequence: number | null;
}

interface RawZcodePartRow {
  id: string;
  message_id: string;
  session_id: string;
  time_created: number;
  time_updated: number;
  data: string;
  sequence: number | null;
}

interface RawZcodeTaskIndexRow {
  task_id: string;
  workspace_path: string;
  title: string;
  model: string | null;
  created_at: number;
  updated_at: number;
}

interface ZcodeMessageData {
  role?: string;
  time?: {
    created?: number;
    completed?: number;
  };
  parentID?: string;
  modelId?: string;
  providerId?: string;
  path?: {
    cwd?: string;
    root?: string;
  };
  contextSnapshot?: {
    envInfo?: {
      cwd?: string;
    };
  };
  tokens?: {
    total?: number;
    input?: number;
    output?: number;
    reasoning?: number;
    cache?: {
      read?: number;
      write?: number;
    };
  };
  error?: {
    name?: string;
    data?: {
      message?: string;
      code?: string;
      attribution?: {
        reason?: string;
      };
    };
  };
}

interface ZcodePartData {
  type?: string;
  text?: string;
  callID?: string;
  tool?: string;
  state?: {
    status?: string;
    input?: unknown;
    output?: unknown;
    error?: string;
    title?: string;
  };
  tokens?: ZcodeMessageData["tokens"];
}

export interface ParsedZcodeSession {
  sessionId: string;
  projectId: string;
  cwd: string | null;
  title: string;
  turns: AppendTurnInput[];
  modelsUsed: string[];
  firstTimestamp: string;
  lastTimestamp: string;
  parentId: string | null;
  taskType: string;
  archived: boolean;
}

const UUID_REGEX = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

function canonicalizePath(p: string): string {
  const abs = resolve(p);
  if (isMacOsTccProtectedPath(abs)) {
    return abs;
  }
  try {
    return realpathSync(abs);
  } catch {
    return abs;
  }
}

function pathsMatchProject(candidatePath: string | null, targetProjectPath: string): boolean {
  if (!candidatePath) return false;
  const candidate = canonicalizePath(candidatePath);
  const target = canonicalizePath(targetProjectPath);
  return (
    candidate === target ||
    target.startsWith(`${candidate}/`) ||
    candidate.startsWith(`${target}/`)
  );
}

/**
 * Encodes an absolute project directory into ZCode's `proj_<normalized>` identifier
 * (e.g. `/Users/jonty/code/ruyi` -> `proj_users-jonty-code-ruyi`).
 */
export function encodeZcodeProjectId(projectPath: string): string {
  const normalized = resolve(projectPath)
    .replace(/^[\\/]+/, "")
    .toLowerCase()
    .replace(/[\\/:]+/g, "-");
  return `proj_${normalized || "default"}`;
}

const SAFE_ZCODE_REST_REGEX = /^[A-Za-z0-9][A-Za-z0-9._-]*$/;

export function normalizeZcodeSessionId(rawId: string | null | undefined): string {
  const cleaned = rawId?.trim() ?? "";
  if (cleaned.startsWith("sess_")) {
    const rest = cleaned.slice("sess_".length);
    if (rest && !rest.includes("..") && SAFE_ZCODE_REST_REGEX.test(rest)) {
      return cleaned;
    }
  }
  if (UUID_REGEX.test(cleaned)) {
    return `sess_${cleaned.toLowerCase()}`;
  }
  return `sess_${randomUUID()}`;
}

function epochMsToIso(ms: unknown): string {
  if (typeof ms === "number" && Number.isFinite(ms) && ms > 0) {
    const normalizedMs = ms < 1e11 ? ms * 1000 : ms;
    const d = new Date(normalizedMs);
    if (!Number.isNaN(d.getTime())) {
      return d.toISOString();
    }
  }
  if (typeof ms === "string" && ms.trim()) {
    const d = new Date(ms);
    if (!Number.isNaN(d.getTime())) {
      return d.toISOString();
    }
  }
  return new Date().toISOString();
}

function isoToEpochMs(iso: string): number {
  const parsed = Date.parse(iso);
  return Number.isNaN(parsed) ? Date.now() : parsed;
}

function generateZcodeEntityId(prefix: "msg" | "part", epochMs: number): string {
  const tsBase36 = Math.max(0, Math.floor(epochMs)).toString(36);
  return `${prefix}_${tsBase36}_${randomUUID()}`;
}

function deriveZcodeTitle(
  explicitTitle: string | null | undefined,
  firstUserText: string | null,
  sessionId: string,
): string {
  if (explicitTitle && explicitTitle.trim().length > 0) {
    return explicitTitle.trim();
  }
  if (firstUserText) {
    const firstLine = firstUserText.split(/\r?\n/)[0]?.trim() ?? "";
    if (firstLine.length > 0) {
      return firstLine.length > 72 ? `${firstLine.slice(0, 71)}…` : firstLine;
    }
  }
  return `ZCode Session ${sessionId.slice(0, 13)}`;
}

function withReadonlySqliteSnapshot<T>(dbPath: string, fn: (db: Database) => T, fallback: T): T {
  if (!existsSync(dbPath)) {
    return fallback;
  }
  try {
    const db = new Database(dbPath, { readonly: true });
    try {
      db.exec("PRAGMA busy_timeout = 2000;");
      return fn(db);
    } finally {
      db.close();
    }
  } catch {
    const snapDir = mkdtempSync(join(tmpdir(), "huma-zcode-db-"));
    try {
      const dstDb = join(snapDir, "db.sqlite");
      copyFileSync(dbPath, dstDb);
      for (const suffix of ["-wal", "-shm"]) {
        const sidecar = `${dbPath}${suffix}`;
        if (existsSync(sidecar)) {
          copyFileSync(sidecar, `${dstDb}${suffix}`);
        }
      }
      const db = new Database(dstDb);
      try {
        return fn(db);
      } finally {
        db.close();
      }
    } catch {
      return fallback;
    } finally {
      rmSync(snapDir, { recursive: true, force: true });
    }
  }
}

function readV2TasksIndexMap(v2TasksDbPath: string): Map<string, RawZcodeTaskIndexRow> {
  return withReadonlySqliteSnapshot(
    v2TasksDbPath,
    (db) => {
      const map = new Map<string, RawZcodeTaskIndexRow>();
      const hasTasks = db
        .query<{ name: string }, []>(
          "SELECT name FROM sqlite_master WHERE type='table' AND name='tasks'",
        )
        .get();
      if (!hasTasks) return map;

      const rows = db
        .query<RawZcodeTaskIndexRow, []>(
          `SELECT task_id, workspace_path, title, model, created_at, updated_at
           FROM tasks
           WHERE deleted = 0`,
        )
        .all();
      for (const r of rows) {
        map.set(r.task_id, r);
      }
      return map;
    },
    new Map<string, RawZcodeTaskIndexRow>(),
  );
}

function mapZcodeTokens(tokens: ZcodeMessageData["tokens"] | undefined): TokenUsage | undefined {
  if (!tokens || typeof tokens !== "object") return undefined;
  const inputTokens = typeof tokens.input === "number" ? tokens.input : undefined;
  const outputTokens = typeof tokens.output === "number" ? tokens.output : undefined;
  const cacheReadTokens =
    tokens.cache && typeof tokens.cache.read === "number" ? tokens.cache.read : undefined;
  const totalTokens =
    typeof tokens.total === "number"
      ? tokens.total
      : inputTokens !== undefined || outputTokens !== undefined
        ? (inputTokens ?? 0) + (outputTokens ?? 0)
        : undefined;
  if (
    inputTokens === undefined &&
    outputTokens === undefined &&
    cacheReadTokens === undefined &&
    totalTokens === undefined
  ) {
    return undefined;
  }
  return {
    inputTokens,
    outputTokens,
    cacheReadTokens,
    totalTokens,
  };
}

function mapZcodeErrorStatus(err: ZcodeMessageData["error"] | undefined): TurnStatus {
  if (!err) return "completed";
  const reason = err.data?.attribution?.reason ?? "";
  const code = err.data?.code ?? "";
  if (reason === "cancelled" || code.includes("cancelled")) {
    return "cancelled";
  }
  return "error";
}

function parseSqliteZcodeSession(
  db: Database,
  row: RawZcodeSessionRow,
  v2Task: RawZcodeTaskIndexRow | undefined,
  options?: ExportSessionOptions,
): ParsedZcodeSession {
  const messageRows = db
    .query<RawZcodeMessageRow, [string]>(
      `SELECT id, session_id, time_created, time_updated, data, sequence
       FROM message
       WHERE session_id = ?
       ORDER BY COALESCE(sequence, time_created) ASC, time_created ASC, id ASC`,
    )
    .all(row.id);

  const partRows = db
    .query<RawZcodePartRow, [string]>(
      `SELECT id, message_id, session_id, time_created, time_updated, data, sequence
       FROM part
       WHERE session_id = ?
       ORDER BY COALESCE(sequence, time_created) ASC, time_created ASC, id ASC`,
    )
    .all(row.id);

  const partsByMsg = new Map<string, RawZcodePartRow[]>();
  for (const p of partRows) {
    const list = partsByMsg.get(p.message_id) ?? [];
    list.push(p);
    partsByMsg.set(p.message_id, list);
  }

  const turns: AppendTurnInput[] = [];
  const modelsSet = new Set<string>();
  if (v2Task?.model && v2Task.model.trim()) {
    modelsSet.add(v2Task.model.trim());
  }

  let firstUserText: string | null = null;
  let inferredCwd: string | null =
    (row.directory && row.directory.trim()) ||
    (row.path && row.path.trim()) ||
    (v2Task?.workspace_path && v2Task.workspace_path.trim()) ||
    null;
  let seq = 0;

  for (const msgRow of messageRows) {
    let msgData: ZcodeMessageData;
    try {
      msgData = JSON.parse(msgRow.data) as ZcodeMessageData;
    } catch {
      continue;
    }

    const role = msgData.role;
    if (role !== "user" && role !== "assistant") {
      continue;
    }

    if (!inferredCwd) {
      inferredCwd =
        msgData.path?.cwd ??
        msgData.path?.root ??
        msgData.contextSnapshot?.envInfo?.cwd ??
        null;
    }

    const msgParts = partsByMsg.get(msgRow.id) ?? [];
    const textParts: string[] = [];
    const reasoningParts: string[] = [];
    const toolCalls: ToolCall[] = [];
    let stepFinishTokens: ZcodeMessageData["tokens"] | undefined;

    for (const pr of msgParts) {
      let partData: ZcodePartData;
      try {
        partData = JSON.parse(pr.data) as ZcodePartData;
      } catch {
        continue;
      }

      if (partData.type === "text" && typeof partData.text === "string" && partData.text.trim()) {
        textParts.push(partData.text.trim());
      } else if (
        partData.type === "reasoning" &&
        typeof partData.text === "string" &&
        partData.text.trim()
      ) {
        reasoningParts.push(partData.text.trim());
      } else if (partData.type === "tool" && typeof partData.tool === "string" && partData.tool) {
        const state = partData.state;
        const rawOutput = state?.output;
        const normalizedOutput =
          typeof rawOutput === "string" && rawOutput.length > 8000
            ? `${rawOutput.slice(0, 8000)}…[+${rawOutput.length - 8000} chars]`
            : rawOutput;
        const toolError =
          typeof state?.error === "string" && state.error
            ? state.error
            : state?.status === "error" && typeof rawOutput === "string"
              ? rawOutput
              : null;

        toolCalls.push({
          id: typeof partData.callID === "string" ? partData.callID : undefined,
          name: partData.tool,
          arguments: state?.input,
          output: normalizedOutput,
          error: toolError,
        });

        if (options?.includeToolResults && typeof normalizedOutput === "string" && normalizedOutput.trim()) {
          textParts.push(normalizedOutput.trim());
        }
      } else if (partData.type === "step-finish" && partData.tokens) {
        stepFinishTokens = partData.tokens;
      }
    }

    let content = textParts.join("\n\n").trim();
    const thinking = reasoningParts.length > 0 ? reasoningParts.join("\n\n") : null;
    const status = mapZcodeErrorStatus(msgData.error);

    if (!content && !thinking && toolCalls.length === 0) {
      if (options?.includeSystemMessages && msgData.error?.data?.message) {
        content = `[Error: ${msgData.error.data.message}]`;
      } else {
        continue;
      }
    }

    if (role === "user" && !firstUserText && content.length > 0) {
      firstUserText = content;
    }

    const model =
      role === "assistant" && typeof msgData.modelId === "string" && msgData.modelId.trim()
        ? msgData.modelId.trim()
        : null;
    if (model) {
      modelsSet.add(model);
    }

    const usage = mapZcodeTokens(msgData.tokens ?? stepFinishTokens);
    const createdAt = epochMsToIso(msgData.time?.created ?? msgRow.time_created);
    const isToolOnly = !content && toolCalls.length > 0;

    seq += 1;
    turns.push({
      sequence: seq,
      role,
      type: isToolOnly ? "tool_call" : "message",
      sourceHarness: "zcode",
      createdAt,
      model,
      status,
      content: content || `[Tool calls: ${toolCalls.map((t) => t.name).join(", ")}]`,
      thinking,
      toolCalls: toolCalls.length > 0 ? toolCalls : undefined,
      usage,
    });
  }

  const explicitTitle =
    (row.title && row.title.trim()) || (v2Task?.title && v2Task.title.trim()) || null;

  return {
    sessionId: row.id,
    projectId: row.project_id,
    cwd: inferredCwd,
    title: deriveZcodeTitle(explicitTitle, firstUserText, row.id),
    turns,
    modelsUsed: Array.from(modelsSet).sort(),
    firstTimestamp: epochMsToIso(row.time_created),
    lastTimestamp: epochMsToIso(row.time_updated),
    parentId: row.parent_id && row.parent_id.trim() ? row.parent_id.trim() : null,
    taskType: row.task_type ?? "interactive",
    archived: Boolean(row.time_archived),
  };
}

function parseFlatZcodeSessionFile(
  filePath: string,
  options?: ExportSessionOptions,
): ParsedZcodeSession | null {
  const ext = filePath.endsWith(".jsonl") ? ".jsonl" : ".json";
  const rawBase = basename(filePath, ext);
  const rawText = readFileSync(filePath, "utf-8").trim();
  if (!rawText) return null;

  let sessionId = rawBase.startsWith("sess_") ? rawBase : `sess_${rawBase}`;
  let cwd: string | null = null;
  let explicitTitle: string | null = null;
  let firstUserText: string | null = null;
  let firstTs: string | null = null;
  let lastTs: string | null = null;
  const modelsSet = new Set<string>();
  const turns: AppendTurnInput[] = [];

  const records: Array<Record<string, unknown>> = [];
  if (ext === ".jsonl") {
    for (const line of rawText.split(/\r?\n/)) {
      if (!line.trim()) continue;
      try {
        records.push(JSON.parse(line) as Record<string, unknown>);
      } catch {
        // ignore malformed line
      }
    }
  } else {
    try {
      const parsed = JSON.parse(rawText) as Record<string, unknown>;
      if (typeof parsed.id === "string" && parsed.id.trim()) sessionId = parsed.id.trim();
      if (typeof parsed.sessionId === "string" && parsed.sessionId.trim()) {
        sessionId = parsed.sessionId.trim();
      }
      if (typeof parsed.directory === "string" && parsed.directory.trim()) {
        cwd = parsed.directory.trim();
      } else if (typeof parsed.cwd === "string" && parsed.cwd.trim()) {
        cwd = parsed.cwd.trim();
      }
      if (typeof parsed.title === "string" && parsed.title.trim()) {
        explicitTitle = parsed.title.trim();
      }
      if (Array.isArray(parsed.messages)) {
        for (const m of parsed.messages) {
          if (m && typeof m === "object") records.push(m as Record<string, unknown>);
        }
      } else if (Array.isArray(parsed.turns)) {
        for (const m of parsed.turns) {
          if (m && typeof m === "object") records.push(m as Record<string, unknown>);
        }
      }
    } catch {
      return null;
    }
  }

  let seq = 0;
  for (const rec of records) {
    if (typeof rec.sessionId === "string" && rec.sessionId.trim()) sessionId = rec.sessionId.trim();
    if (!cwd && typeof rec.cwd === "string" && rec.cwd.trim()) cwd = rec.cwd.trim();
    if (!cwd && typeof rec.directory === "string" && rec.directory.trim()) {
      cwd = rec.directory.trim();
    }
    if (!explicitTitle && typeof rec.title === "string" && rec.title.trim()) {
      explicitTitle = rec.title.trim();
    }

    const role = rec.role;
    if (role !== "user" && role !== "assistant") continue;

    const ts = epochMsToIso(rec.timestamp ?? rec.createdAt ?? rec.time_created);
    if (!firstTs) firstTs = ts;
    lastTs = ts;

    const content = typeof rec.content === "string" ? rec.content.trim() : "";
    const thinking =
      typeof rec.thinking === "string" && rec.thinking.trim()
        ? rec.thinking.trim()
        : typeof rec.reasoning === "string" && rec.reasoning.trim()
          ? rec.reasoning.trim()
          : null;

    const toolCalls: ToolCall[] = [];
    if (Array.isArray(rec.toolCalls)) {
      for (const tc of rec.toolCalls) {
        if (tc && typeof tc === "object" && typeof (tc as ToolCall).name === "string") {
          toolCalls.push(tc as ToolCall);
        }
      }
    }

    if (!content && !thinking && toolCalls.length === 0 && !options?.includeSystemMessages) {
      continue;
    }
    if (role === "user" && !firstUserText && content) firstUserText = content;
    const model = typeof rec.model === "string" && rec.model.trim() ? rec.model.trim() : null;
    if (model) modelsSet.add(model);

    seq += 1;
    turns.push({
      sequence: seq,
      role,
      type: !content && toolCalls.length > 0 ? "tool_call" : "message",
      sourceHarness: "zcode",
      createdAt: ts,
      model,
      content: content || `[Tool calls: ${toolCalls.map((t) => t.name).join(", ")}]`,
      thinking,
      toolCalls: toolCalls.length > 0 ? toolCalls : undefined,
    });
  }

  const mtimeIso = statSync(filePath).mtime.toISOString();
  return {
    sessionId,
    projectId: cwd ? encodeZcodeProjectId(cwd) : "proj_default",
    cwd,
    title: deriveZcodeTitle(explicitTitle, firstUserText, sessionId),
    turns,
    modelsUsed: Array.from(modelsSet).sort(),
    firstTimestamp: firstTs ?? mtimeIso,
    lastTimestamp: lastTs ?? mtimeIso,
    parentId: null,
    taskType: "interactive",
    archived: false,
  };
}

function synthesizeZcodeContext(parsed: ParsedZcodeSession): string {
  const lines: string[] = [
    `# ${parsed.title}`,
    "",
    `- **Source Harness**: \`zcode\``,
    `- **Session ID**: \`${parsed.sessionId}\``,
  ];
  if (parsed.cwd) {
    lines.push(`- **Workspace**: \`${parsed.cwd}\``);
  }
  if (parsed.modelsUsed.length > 0) {
    lines.push(`- **Models**: ${parsed.modelsUsed.map((m) => `\`${m}\``).join(", ")}`);
  }
  lines.push(`- **Captured Turns**: ${parsed.turns.length}`);

  const userTurns = parsed.turns.filter((t) => t.role === "user" && t.content.trim().length > 0);
  if (userTurns.length > 0) {
    lines.push("", "## User Requests");
    for (const u of userTurns.slice(-10)) {
      const compact = u.content.replace(/\s+/g, " ").trim();
      lines.push(`- [#${String(u.sequence ?? 0).padStart(4, "0")}] ${compact.slice(0, 240)}`);
    }
  }
  lines.push("");
  return lines.join("\n");
}

function backupSqliteFile(zcodeDir: string, dbPath: string, label: string): string | undefined {
  if (!existsSync(dbPath)) {
    return undefined;
  }
  const backupsDir = join(zcodeDir, ".huma-backups");
  mkdirSync(backupsDir, { recursive: true });
  const stamp = new Date().toISOString().replace(/[:.]/g, "-");
  const backupPath = join(backupsDir, `${label}.${stamp}.sqlite`);
  copyFileSync(dbPath, backupPath);
  for (const suffix of ["-wal", "-shm"]) {
    const sidecar = `${dbPath}${suffix}`;
    if (existsSync(sidecar)) {
      copyFileSync(sidecar, `${backupPath}${suffix}`);
    }
  }
  return backupPath;
}

function isSyntheticToolPlaceholder(content: string): boolean {
  return /^\[Tool calls?:\s*[^\]]+\]$/.test(content.trim());
}

function ensureZcodeCliSchema(db: Database): void {
  db.exec(`
    CREATE TABLE IF NOT EXISTS session (
      id text primary key,
      project_id text not null,
      workspace_id text,
      parent_id text,
      slug text not null,
      directory text not null,
      path text,
      title text not null,
      version text not null,
      share_url text,
      summary_additions integer,
      summary_deletions integer,
      summary_files integer,
      summary_diffs text,
      revert text,
      permission text,
      time_created integer not null,
      time_updated integer not null,
      time_compacting integer,
      time_archived integer,
      task_type text not null default 'interactive',
      title_source text not null default 'first_input',
      title_message_id text,
      time_title_updated integer,
      trace_id text
    );
    CREATE INDEX IF NOT EXISTS session_project_idx on session(project_id);
    CREATE INDEX IF NOT EXISTS session_workspace_idx on session(workspace_id);
    CREATE INDEX IF NOT EXISTS session_parent_idx on session(parent_id);
    CREATE TABLE IF NOT EXISTS message (
      id text primary key,
      session_id text not null references session(id) on delete cascade,
      time_created integer not null,
      time_updated integer not null,
      data text not null,
      sequence integer
    );
    CREATE INDEX IF NOT EXISTS message_session_time_created_id_idx
      on message(session_id, time_created, id);
    CREATE TABLE IF NOT EXISTS part (
      id text primary key,
      message_id text not null references message(id) on delete cascade,
      session_id text not null,
      time_created integer not null,
      time_updated integer not null,
      data text not null,
      sequence integer
    );
    CREATE INDEX IF NOT EXISTS part_message_id_id_idx on part(message_id, id);
    CREATE INDEX IF NOT EXISTS part_session_idx on part(session_id);
  `);
}

function writeZcodeCliSqliteSession(
  cliDbPath: string,
  sessionId: string,
  targetCwd: string,
  snapshot: HistoricalSessionSnapshot,
  force: boolean,
): void {
  mkdirSync(dirname(cliDbPath), { recursive: true });
  const db = new Database(cliDbPath);
  try {
    db.exec("PRAGMA busy_timeout = 3000;");
    ensureZcodeCliSchema(db);

    const existing = db
      .query<{ id: string }, [string]>("SELECT id FROM session WHERE id = ?")
      .get(sessionId);
    if (existing && !force) {
      throw new Error(
        `ZCode session "${sessionId}" already exists in "${cliDbPath}". Pass --force to overwrite it safely.`,
      );
    }

    const createdMs = isoToEpochMs(snapshot.meta.createdAt);
    const updatedMs = isoToEpochMs(snapshot.meta.updatedAt);
    const projectId = encodeZcodeProjectId(targetCwd);
    const traceId = randomUUID();

    const sessionTableCols = new Set(
      db.query<{ name: string }, []>("PRAGMA table_info(session)").all().map((c) => c.name),
    );

    const sessionValues: Record<string, string | number | null> = {
      id: sessionId,
      project_id: projectId,
      workspace_id: null,
      parent_id: null,
      slug: sessionId,
      directory: targetCwd,
      path: targetCwd,
      title: snapshot.meta.title,
      version: "0.16.9",
      permission: JSON.stringify({ mode: "build" }),
      time_created: createdMs,
      time_updated: updatedMs,
      task_type: "interactive",
      title_source: "custom",
      time_title_updated: updatedMs,
      trace_id: traceId,
    };

    const cols = Object.keys(sessionValues).filter((c) => sessionTableCols.has(c));
    const placeholders = cols.map(() => "?").join(", ");
    const updates = cols
      .filter((c) => c !== "id")
      .map((c) => `${c} = excluded.${c}`)
      .join(", ");

    const tx = db.transaction(() => {
      db.query("DELETE FROM part WHERE session_id = ?").run(sessionId);
      db.query("DELETE FROM message WHERE session_id = ?").run(sessionId);

      db.query(
        `INSERT INTO session (${cols.join(", ")}) VALUES (${placeholders})
         ON CONFLICT(id) DO UPDATE SET ${updates}`,
      ).run(...cols.map((c) => sessionValues[c] ?? null));

      const insertMsg = db.query(
        `INSERT INTO message (id, session_id, time_created, time_updated, data, sequence)
         VALUES (?, ?, ?, ?, ?, ?)`,
      );
      const insertPart = db.query(
        `INSERT INTO part (id, message_id, session_id, time_created, time_updated, data, sequence)
         VALUES (?, ?, ?, ?, ?, ?, ?)`,
      );

      let msgSeq = 0;
      let lastUserMsgId: string | undefined;

      for (const turn of snapshot.turns) {
        if (turn.role !== "user" && turn.role !== "assistant") {
          continue;
        }
        const turnMs = isoToEpochMs(turn.createdAt);
        const msgId = generateZcodeEntityId("msg", turnMs + msgSeq);

        if (turn.role === "user") {
          lastUserMsgId = msgId;
          const userData = {
            role: "user",
            time: { created: turnMs },
            agent: "zcode-agent",
            contextSnapshot: {
              envInfo: { cwd: targetCwd },
            },
          };
          insertMsg.run(msgId, sessionId, turnMs, turnMs, JSON.stringify(userData), msgSeq);

          const partId = generateZcodeEntityId("part", turnMs);
          insertPart.run(
            partId,
            msgId,
            sessionId,
            turnMs,
            turnMs,
            JSON.stringify({
              type: "text",
              text: turn.content,
              time: { start: turnMs, end: turnMs },
            }),
            0,
          );
          msgSeq += 1;
          continue;
        }

        // Assistant turn
        const tokensObj = turn.usage
          ? {
              total:
                turn.usage.totalTokens ??
                (turn.usage.inputTokens ?? 0) + (turn.usage.outputTokens ?? 0),
              input: turn.usage.inputTokens ?? 0,
              output: turn.usage.outputTokens ?? 0,
              reasoning: 0,
              cache: {
                read: turn.usage.cacheReadTokens ?? 0,
                write: 0,
              },
            }
          : undefined;

        const assistantData: Record<string, unknown> = {
          role: "assistant",
          time: { created: turnMs, completed: turnMs },
          ...(lastUserMsgId ? { parentID: lastUserMsgId } : {}),
          ...(turn.model ? { modelId: turn.model } : {}),
          agent: "zcode-agent",
          path: { cwd: targetCwd, root: targetCwd },
          ...(tokensObj ? { tokens: tokensObj } : {}),
          finish: turn.toolCalls && turn.toolCalls.length > 0 ? "tool-calls" : "stop",
        };
        insertMsg.run(msgId, sessionId, turnMs, turnMs, JSON.stringify(assistantData), msgSeq);

        let partSeq = 0;
        insertPart.run(
          generateZcodeEntityId("part", turnMs + partSeq),
          msgId,
          sessionId,
          turnMs,
          turnMs,
          JSON.stringify({ type: "step-start" }),
          partSeq,
        );
        partSeq += 1;

        if (turn.thinking) {
          insertPart.run(
            generateZcodeEntityId("part", turnMs + partSeq),
            msgId,
            sessionId,
            turnMs,
            turnMs,
            JSON.stringify({
              type: "reasoning",
              text: turn.thinking,
              time: { start: turnMs, end: turnMs },
            }),
            partSeq,
          );
          partSeq += 1;
        }

        if (turn.toolCalls && turn.toolCalls.length > 0) {
          for (let idx = 0; idx < turn.toolCalls.length; idx += 1) {
            const tc = turn.toolCalls[idx]!;
            const callId = tc.id ?? `call_${randomUUID().replace(/-/g, "").slice(0, 24)}`;
            const outputStr =
              tc.output !== undefined
                ? typeof tc.output === "string"
                  ? tc.output
                  : JSON.stringify(tc.output)
                : "";
            insertPart.run(
              generateZcodeEntityId("part", turnMs + partSeq),
              msgId,
              sessionId,
              turnMs,
              turnMs,
              JSON.stringify({
                type: "tool",
                callID: callId,
                declarationIndex: idx,
                tool: tc.name,
                state: {
                  status: tc.error ? "error" : "completed",
                  input: tc.arguments ?? {},
                  output: outputStr,
                  ...(tc.error ? { error: tc.error } : {}),
                  title: tc.name,
                  time: { start: turnMs, end: turnMs },
                },
              }),
              partSeq,
            );
            partSeq += 1;
          }
        }

        const visibleText =
          turn.toolCalls && turn.toolCalls.length > 0 && isSyntheticToolPlaceholder(turn.content)
            ? ""
            : turn.content;
        if (visibleText.trim().length > 0) {
          insertPart.run(
            generateZcodeEntityId("part", turnMs + partSeq),
            msgId,
            sessionId,
            turnMs,
            turnMs,
            JSON.stringify({
              type: "text",
              text: visibleText,
              time: { start: turnMs, end: turnMs },
            }),
            partSeq,
          );
          partSeq += 1;
        }

        insertPart.run(
          generateZcodeEntityId("part", turnMs + partSeq),
          msgId,
          sessionId,
          turnMs,
          turnMs,
          JSON.stringify({
            type: "step-finish",
            reason: turn.toolCalls && turn.toolCalls.length > 0 ? "tool-calls" : "stop",
            cost: 0,
            ...(tokensObj ? { tokens: tokensObj } : {}),
          }),
          partSeq,
        );

        msgSeq += 1;
      }
    });

    tx();
  } finally {
    db.close();
  }
}

function upsertZcodeV2TaskIndex(
  v2TasksDbPath: string,
  sessionId: string,
  targetCwd: string,
  snapshot: HistoricalSessionSnapshot,
): void {
  mkdirSync(dirname(v2TasksDbPath), { recursive: true });
  const db = new Database(v2TasksDbPath);
  try {
    db.exec("PRAGMA busy_timeout = 3000;");
    db.exec(`
      CREATE TABLE IF NOT EXISTS tasks (
        workspace_key TEXT NOT NULL,
        workspace_path TEXT NOT NULL,
        workspace_identity TEXT,
        task_id TEXT NOT NULL,
        title TEXT NOT NULL DEFAULT '',
        task_status TEXT,
        provider TEXT,
        mode TEXT NOT NULL DEFAULT 'build',
        model TEXT,
        migration_source TEXT,
        forked_from_task_id TEXT,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL,
        unread_at INTEGER,
        last_unread_at INTEGER NOT NULL DEFAULT 0,
        pinned INTEGER NOT NULL DEFAULT 0,
        archived INTEGER NOT NULL DEFAULT 0,
        deleted INTEGER NOT NULL DEFAULT 0,
        title_overridden INTEGER NOT NULL DEFAULT 0,
        meta_json TEXT NOT NULL DEFAULT '{}',
        searchable_text TEXT NOT NULL DEFAULT '',
        cron_automation_id TEXT,
        off_peak_task_id TEXT,
        PRIMARY KEY (workspace_key, task_id)
      );
      CREATE TABLE IF NOT EXISTS task_group_view_node_orders (
        node_type TEXT NOT NULL,
        node_key TEXT NOT NULL,
        sort_order INTEGER NOT NULL,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL,
        PRIMARY KEY (node_type, node_key)
      );
    `);

    const createdMs = isoToEpochMs(snapshot.meta.createdAt);
    const updatedMs = isoToEpochMs(snapshot.meta.updatedAt);
    const lastModel =
      [...snapshot.turns].reverse().find((t) => t.role === "assistant" && t.model)?.model ?? null;
    const searchable = snapshot.turns
      .map((t) => t.content)
      .join("\n")
      .slice(0, 4000);
    const metaJson = JSON.stringify({
      taskId: sessionId,
      title: snapshot.meta.title,
      workspacePath: targetCwd,
      createdAt: createdMs,
      updatedAt: updatedMs,
      mode: "build",
      ...(lastModel ? { model: lastModel } : {}),
    });

    db.query(
      `INSERT INTO tasks (
        workspace_key, workspace_path, task_id, title, task_status, mode, model,
        created_at, updated_at, archived, deleted, meta_json, searchable_text
      ) VALUES (?, ?, ?, ?, 'completed', 'build', ?, ?, ?, 0, 0, ?, ?)
      ON CONFLICT(workspace_key, task_id) DO UPDATE SET
        workspace_path = excluded.workspace_path,
        title = excluded.title,
        model = excluded.model,
        updated_at = excluded.updated_at,
        deleted = 0,
        meta_json = excluded.meta_json,
        searchable_text = excluded.searchable_text`,
    ).run(
      targetCwd,
      targetCwd,
      sessionId,
      snapshot.meta.title,
      lastModel,
      createdMs,
      updatedMs,
      metaJson,
      searchable,
    );

    const nodeKey = JSON.stringify([targetCwd, sessionId]);
    db.query(
      `INSERT OR IGNORE INTO task_group_view_node_orders (
        node_type, node_key, sort_order, created_at, updated_at
      ) VALUES ('task', ?, 0, ?, ?)`,
    ).run(nodeKey, createdMs, updatedMs);
  } finally {
    db.close();
  }
}

export class ZcodeAdapter implements HarnessAdapter {
  readonly id = "zcode" as const;
  readonly displayName = "ZCode";

  readonly zcodeDir: string;
  readonly cliDbPath: string;
  readonly v2Dir: string;
  readonly v2TasksDbPath: string;

  constructor(options?: ZcodeAdapterOptions) {
    const baseHome = options?.homeDir ?? homedir();
    const envHome = options?.env?.ZCODE_HOME?.trim();
    this.zcodeDir =
      options?.zcodeDir ??
      (envHome && envHome.length > 0 ? resolve(envHome) : join(baseHome, ".zcode"));
    this.cliDbPath = join(this.zcodeDir, "cli", "db", "db.sqlite");
    this.v2Dir = join(this.zcodeDir, "v2");
    this.v2TasksDbPath = join(this.v2Dir, "tasks-index.sqlite");
  }

  async detect(): Promise<HarnessDetectionResult> {
    const candidates = [
      this.cliDbPath,
      join(this.zcodeDir, "cli"),
      this.v2TasksDbPath,
      this.v2Dir,
      join(this.zcodeDir, "sessions"),
      this.zcodeDir,
    ];
    for (const candidate of candidates) {
      if (existsSync(candidate)) {
        return {
          harness: this.id,
          displayName: this.displayName,
          detected: true,
          dataDir: candidate,
        };
      }
    }
    return {
      harness: this.id,
      displayName: this.displayName,
      detected: false,
      dataDir: null,
    };
  }

  private collectFlatSessionFiles(): string[] {
    const dirs = [join(this.zcodeDir, "sessions"), join(this.zcodeDir, "cli", "sessions")];
    const files: string[] = [];
    for (const dir of dirs) {
      if (!existsSync(dir)) continue;
      for (const entry of readdirSync(dir, { withFileTypes: true })) {
        if (
          entry.isFile() &&
          (entry.name.endsWith(".jsonl") || entry.name.endsWith(".json"))
        ) {
          files.push(join(dir, entry.name));
        }
      }
    }
    return files;
  }

  private loadAllParsedSessions(options?: ExportSessionOptions): ParsedZcodeSession[] {
    const v2TasksMap = readV2TasksIndexMap(this.v2TasksDbPath);
    const seenIds = new Set<string>();

    const sqliteSessions = withReadonlySqliteSnapshot<ParsedZcodeSession[]>(
      this.cliDbPath,
      (db) => {
        const hasSessionTable = db
          .query<{ name: string }, []>(
            "SELECT name FROM sqlite_master WHERE type='table' AND name='session'",
          )
          .get();
        if (!hasSessionTable) return [];

        const rows = db
          .query<RawZcodeSessionRow, []>(
            `SELECT
              id, project_id, workspace_id, parent_id, slug, directory, path,
              title, version, time_created, time_updated, time_archived, task_type
             FROM session
             ORDER BY time_updated DESC`,
          )
          .all();

        const results: ParsedZcodeSession[] = [];
        for (const row of rows) {
          const parsed = parseSqliteZcodeSession(db, row, v2TasksMap.get(row.id), options);
          seenIds.add(parsed.sessionId);
          results.push(parsed);
        }
        return results;
      },
      [],
    );

    const flatSessions: ParsedZcodeSession[] = [];
    for (const filePath of this.collectFlatSessionFiles()) {
      const parsed = parseFlatZcodeSessionFile(filePath, options);
      if (parsed && !seenIds.has(parsed.sessionId)) {
        seenIds.add(parsed.sessionId);
        flatSessions.push(parsed);
      }
    }

    return [...sqliteSessions, ...flatSessions];
  }

  async listSessions(filter?: ListSessionsFilter): Promise<RawHarnessSessionSummary[]> {
    const allParsed = this.loadAllParsedSessions();
    const summaries: RawHarnessSessionSummary[] = [];

    for (const parsed of allParsed) {
      if (!filter?.includeSubagents) {
        if (parsed.parentId || parsed.taskType === "selection_side_chat") {
          continue;
        }
      }
      if (parsed.turns.length === 0) {
        continue;
      }
      if (filter?.projectPath && !pathsMatchProject(parsed.cwd, filter.projectPath)) {
        continue;
      }

      summaries.push({
        harness: "zcode",
        conversationId: parsed.sessionId,
        title: parsed.title,
        projectPath: parsed.cwd,
        workspacePaths: parsed.cwd ? [parsed.cwd] : [],
        updatedAt: parsed.lastTimestamp,
        stepCount: parsed.turns.length,
        status: parsed.archived ? "archived" : "idle",
        harnessProjectId: parsed.projectId,
        parentConversationId: parsed.parentId,
        hasTranscript: true,
      });
    }

    summaries.sort((a, b) => b.updatedAt.localeCompare(a.updatedAt));
    if (filter?.limit && filter.limit > 0) {
      return summaries.slice(0, filter.limit);
    }
    return summaries;
  }

  async listConversations(filter?: ListSessionsFilter): Promise<RawHarnessSessionSummary[]> {
    return this.listSessions(filter);
  }

  async exportSession(
    conversationId: string,
    options?: ExportSessionOptions,
  ): Promise<ExportedHarnessSession> {
    const allParsed = this.loadAllParsedSessions(options);
    const matched = allParsed.find(
      (s) => s.sessionId === conversationId || s.sessionId === `sess_${conversationId}`,
    );

    if (!matched) {
      throw new Error(`ZCode session "${conversationId}" not found under ${this.zcodeDir}.`);
    }

    const metadata: Record<string, unknown> = {
      zcodeProjectId: matched.projectId,
      zcodeTaskType: matched.taskType,
    };
    if (matched.modelsUsed.length > 0) {
      metadata.modelsUsed = matched.modelsUsed;
    }

    return {
      meta: {
        title: matched.title,
        sourceHarness: "zcode",
        sourceConversationId: matched.sessionId,
        codeCommitSha: null,
        codeBranch: null,
        tags: ["zcode"],
        metadata,
        createdAt: matched.firstTimestamp,
        updatedAt: matched.lastTimestamp,
      },
      projectPath: matched.cwd,
      turns: matched.turns,
      artifacts: [],
      contextMarkdown: synthesizeZcodeContext(matched),
    };
  }

  async restoreSession(
    snapshot: HistoricalSessionSnapshot,
    options: RestoreSessionOptions,
  ): Promise<RestoreSessionResult> {
    const handoffBundle = materializeHandoffBundle(options.paths, snapshot, {
      outDir: options.outDir,
      targetHarness: "zcode",
    });

    const targetCwd = canonicalizePath(options.targetProjectPath ?? process.cwd());
    const requestedMode = options.mode ?? "auto";

    if (requestedMode === "handoff" || options.dryRun) {
      const launchCommand = `cd ${JSON.stringify(targetCwd)} && zcode -p "Read ${handoffBundle.handoffPath} and continue the restored session."`;
      return {
        harness: "zcode",
        mode: "handoff",
        handoffBundle,
        launchCommand,
        instructions: `Materialized ZCode handoff at ${handoffBundle.handoffPath}\nContinue with: ${launchCommand}`,
      };
    }

    const sessionId =
      snapshot.meta.sourceHarness === "zcode"
        ? normalizeZcodeSessionId(snapshot.meta.sourceConversationId)
        : `sess_${randomUUID()}`;

    // Pre-check collision before creating backups so a collision error leaves zero side effects
    if (!options.force && existsSync(this.cliDbPath)) {
      const collides = withReadonlySqliteSnapshot(
        this.cliDbPath,
        (db) => {
          const hasTbl = db
            .query<{ name: string }, []>(
              "SELECT name FROM sqlite_master WHERE type='table' AND name='session'",
            )
            .get();
          if (!hasTbl) return false;
          return Boolean(
            db.query<{ id: string }, [string]>("SELECT id FROM session WHERE id = ?").get(sessionId),
          );
        },
        false,
      );
      if (collides) {
        throw new Error(
          `ZCode session "${sessionId}" already exists in "${this.cliDbPath}". Pass --force to overwrite it safely.`,
        );
      }
    }

    const backupPath = backupSqliteFile(this.zcodeDir, this.cliDbPath, "cli-db");
    writeZcodeCliSqliteSession(this.cliDbPath, sessionId, targetCwd, snapshot, Boolean(options.force));

    if (existsSync(this.v2Dir) || existsSync(this.v2TasksDbPath)) {
      backupSqliteFile(this.zcodeDir, this.v2TasksDbPath, "v2-tasks-index");
      upsertZcodeV2TaskIndex(this.v2TasksDbPath, sessionId, targetCwd, snapshot);
    }

    const launchCommand = `cd ${JSON.stringify(targetCwd)} && zcode --resume ${sessionId}`;
    return {
      harness: "zcode",
      mode: "native",
      conversationId: sessionId,
      nativePath: this.cliDbPath,
      backupPath,
      handoffBundle,
      launchCommand,
      instructions: [
        `Wrote native ZCode session "${snapshot.meta.title}" (${sessionId}, ${snapshot.turns.length} turn(s)) to: ${this.cliDbPath}`,
        ...(backupPath ? [`DB Backup: ${backupPath}`] : []),
        `Resume natively in ZCode CLI: ${launchCommand}`,
      ].join("\n"),
    };
  }
}

export function createZcodeAdapter(options?: ZcodeAdapterOptions): ZcodeAdapter {
  return new ZcodeAdapter(options);
}
