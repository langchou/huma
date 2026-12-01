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
import { basename, dirname, join, posix, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import {
  type AppendTurnInput,
  type HistoricalSessionSnapshot,
  materializeHandoffBundle,
  sha256Hex,
  type Turn,
} from "@huma/core";
import { collectAntigravityArtifacts } from "../antigravity/artifacts.ts";
import {
  ANTIGRAVITY_NATIVE_DB_KEY,
  ANTIGRAVITY_NATIVE_PB_KEY,
  ANTIGRAVITY_NATIVE_SUMMARY_KEY,
  ANTIGRAVITY_NATIVE_TRANSCRIPT_FULL_KEY,
  ANTIGRAVITY_NATIVE_TRANSCRIPT_KEY,
  backupFileWithSidecars,
  isValidSqliteBytes,
  removeSqliteSidecars,
  sqliteDbContentEquals,
  trySnapshotSqliteConversationDb,
} from "../antigravity/native-mirror.ts";
import {
  type AntigravitySummaryRow,
  listBrainConversationDirs,
  normalizeSqliteTimestamp,
  parseWorkspaceUris,
} from "../antigravity/summary-db.ts";
import { parseAntigravityTranscriptFiles } from "../antigravity/transcript.ts";
import type {
  ExportedArtifact,
  ExportedHarnessSession,
  ExportSessionOptions,
  HarnessAdapter,
  HarnessDetectionResult,
  ListSessionsFilter,
  RawHarnessSessionSummary,
  RestoreSessionOptions,
  RestoreSessionResult,
} from "../types.ts";

export const AGY_CLI_NATIVE_PREFIX = ".huma-native/agy-cli";
export const AGY_CLI_NATIVE_DB_KEY = `${AGY_CLI_NATIVE_PREFIX}/conversation.db`;
export const AGY_CLI_NATIVE_PB_KEY = `${AGY_CLI_NATIVE_PREFIX}/conversation.pb`;
export const AGY_CLI_NATIVE_SUMMARY_KEY = `${AGY_CLI_NATIVE_PREFIX}/summary.json`;
export const AGY_CLI_NATIVE_TRANSCRIPT_KEY = `${AGY_CLI_NATIVE_PREFIX}/transcript.jsonl`;
export const AGY_CLI_NATIVE_TRANSCRIPT_FULL_KEY = `${AGY_CLI_NATIVE_PREFIX}/transcript_full.jsonl`;

export interface AgyCliAdapterOptions {
  homeDir?: string;
  agyCliDir?: string;
  env?: Record<string, string | undefined>;
}

interface AgyCliMetadataFile {
  conversations?: Record<
    string,
    {
      is_internal?: boolean;
      last_modified_time?: string;
    }
  >;
}

function canonicalizePath(p: string): string {
  const abs = resolve(p);
  try {
    return realpathSync(abs);
  } catch {
    return abs;
  }
}

function pathsMatchProject(workspacePaths: string[], targetProjectPath: string): boolean {
  const target = canonicalizePath(targetProjectPath);
  for (const wp of workspacePaths) {
    const candidate = canonicalizePath(wp);
    if (
      candidate === target ||
      target.startsWith(`${candidate}/`) ||
      candidate.startsWith(`${target}/`)
    ) {
      return true;
    }
  }
  return false;
}

function bytesEqual(a: Uint8Array, b: Uint8Array): boolean {
  if (a.byteLength !== b.byteLength) return false;
  for (let i = 0; i < a.byteLength; i += 1) {
    if (a[i] !== b[i]) return false;
  }
  return true;
}

function writeFileAtomic(targetPath: string, bytes: Uint8Array | string): void {
  mkdirSync(dirname(targetPath), { recursive: true });
  const tmpPath = `${targetPath}.huma-tmp-${process.pid}-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
  try {
    if (typeof bytes === "string") {
      writeFileSync(tmpPath, bytes, "utf-8");
    } else {
      writeFileSync(tmpPath, bytes);
    }
    renameSync(tmpPath, targetPath);
  } catch (err) {
    rmSync(tmpPath, { force: true });
    throw err;
  }
}

const SAFE_CONVERSATION_ID_REGEX = /^[A-Za-z0-9][A-Za-z0-9._-]*$/;

export function sanitizeConversationId(rawId: string): string {
  const trimmed = rawId.trim();
  if (
    !trimmed ||
    trimmed === "." ||
    trimmed === ".." ||
    trimmed.includes("..") ||
    !SAFE_CONVERSATION_ID_REGEX.test(trimmed)
  ) {
    throw new Error(`Invalid Antigravity CLI conversation ID: "${rawId}"`);
  }
  return trimmed;
}

function formatSqliteTimestamp(iso: string): string {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) {
    return new Date().toISOString().replace("T", " ").replace("Z", "+00:00");
  }
  return d.toISOString().replace("T", " ").replace("Z", "+00:00");
}

function queryAgyCliSummaryRows(db: Database): AntigravitySummaryRow[] {
  db.exec("PRAGMA busy_timeout = 2000;");
  const rows = db
    .query<
      {
        conversation_id: string;
        title: string;
        preview: string;
        step_count: number;
        last_modified_time: string;
        workspace_uris: string;
        status: string;
        project_id: string;
        parent_conversation_id: string;
        nesting_depth: number;
      },
      []
    >(
      `SELECT
        conversation_id,
        title,
        preview,
        step_count,
        last_modified_time,
        workspace_uris,
        status,
        project_id,
        parent_conversation_id,
        nesting_depth
      FROM conversation_summaries
      ORDER BY last_modified_time DESC`,
    )
    .all();

  return rows.map((row) => ({
    conversationId: row.conversation_id,
    title: row.title ?? "",
    preview: row.preview ?? "",
    stepCount: Number(row.step_count ?? 0),
    lastModifiedTime: normalizeSqliteTimestamp(row.last_modified_time),
    workspacePaths: parseWorkspaceUris(row.workspace_uris),
    status: row.status ?? "",
    projectId: row.project_id ?? "",
    parentConversationId: row.parent_conversation_id ?? "",
    nestingDepth: Number(row.nesting_depth ?? 0),
  }));
}

/**
 * Reads `conversation_summaries.db` without mutating the source directory.
 * Falls back to a writable temporary snapshot copy when SQLite WAL-mode databases
 * have unlinked `-shm` files (which cause `SQLITE_CANTOPEN` under `SQLITE_OPEN_READONLY`).
 */
export function readAgyCliSummaries(agyCliDir: string): AntigravitySummaryRow[] {
  const dbPath = join(agyCliDir, "conversation_summaries.db");
  if (!existsSync(dbPath)) {
    return [];
  }

  try {
    const db = new Database(dbPath, { readonly: true });
    try {
      return queryAgyCliSummaryRows(db);
    } finally {
      db.close();
    }
  } catch {
    const snapshotDir = mkdtempSync(join(tmpdir(), "huma-agycli-db-"));
    try {
      const dstDb = join(snapshotDir, "conversation_summaries.db");
      copyFileSync(dbPath, dstDb);
      for (const suffix of ["-wal", "-shm"]) {
        const srcSidecar = `${dbPath}${suffix}`;
        if (existsSync(srcSidecar)) {
          copyFileSync(srcSidecar, `${dstDb}${suffix}`);
        }
      }
      const db = new Database(dstDb);
      try {
        return queryAgyCliSummaryRows(db);
      } finally {
        db.close();
      }
    } catch {
      return [];
    } finally {
      rmSync(snapshotDir, { recursive: true, force: true });
    }
  }
}

function readLastConversationsById(agyCliDir: string): Map<string, string[]> {
  const result = new Map<string, string[]>();
  const cachePath = join(agyCliDir, "cache", "last_conversations.json");
  if (!existsSync(cachePath)) {
    return result;
  }
  try {
    const raw = JSON.parse(readFileSync(cachePath, "utf-8")) as Record<string, unknown>;
    for (const [workspacePath, convId] of Object.entries(raw)) {
      if (typeof convId === "string" && convId.trim() && workspacePath.trim()) {
        const list = result.get(convId.trim()) ?? [];
        list.push(workspacePath.trim());
        result.set(convId.trim(), list);
      }
    }
  } catch {
    // Ignore malformed cache file
  }
  return result;
}

function readConversationMetadataMap(
  agyCliDir: string,
): Map<string, { isInternal: boolean; lastModifiedTime?: string }> {
  const result = new Map<string, { isInternal: boolean; lastModifiedTime?: string }>();
  const metaPath = join(agyCliDir, "cache", "conversation_metadata.json");
  if (!existsSync(metaPath)) {
    return result;
  }
  try {
    const parsed = JSON.parse(readFileSync(metaPath, "utf-8")) as AgyCliMetadataFile;
    if (parsed.conversations && typeof parsed.conversations === "object") {
      for (const [convId, entry] of Object.entries(parsed.conversations)) {
        if (entry && typeof entry === "object") {
          result.set(convId, {
            isInternal: Boolean(entry.is_internal),
            lastModifiedTime:
              typeof entry.last_modified_time === "string" ? entry.last_modified_time : undefined,
          });
        }
      }
    }
  } catch {
    // Ignore malformed metadata file
  }
  return result;
}

function updateLastConversationsCache(
  agyCliDir: string,
  workspacePath: string,
  conversationId: string,
): void {
  const cachePath = join(agyCliDir, "cache", "last_conversations.json");
  let current: Record<string, string> = {};
  if (existsSync(cachePath)) {
    try {
      const parsed = JSON.parse(readFileSync(cachePath, "utf-8")) as unknown;
      if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
        for (const [k, v] of Object.entries(parsed as Record<string, unknown>)) {
          if (typeof v === "string") {
            current[k] = v;
          }
        }
      }
    } catch {
      current = {};
    }
  }
  current[workspacePath] = conversationId;
  writeFileAtomic(cachePath, `${JSON.stringify(current, null, 2)}\n`);
}

function deriveAgyCliTitle(
  summary: AntigravitySummaryRow | undefined,
  firstUserPrompt: string | null,
  conversationId: string,
): string {
  if (summary?.title && summary.title.trim().length > 0) {
    return summary.title.trim();
  }
  if (firstUserPrompt) {
    const firstLine = firstUserPrompt.split(/\r?\n/)[0]?.trim() ?? "";
    if (firstLine.length > 0) {
      return firstLine.length > 72 ? `${firstLine.slice(0, 71)}…` : firstLine;
    }
  }
  return `Antigravity CLI Session ${conversationId.slice(0, 8)}`;
}

function synthesizeAgyCliContext(input: {
  title: string;
  conversationId: string;
  projectPath: string | null;
  turns: AppendTurnInput[];
  modelsUsed: string[];
  artifacts: ExportedArtifact[];
}): string {
  const lines: string[] = [
    `# ${input.title}`,
    "",
    `- **Source Harness**: \`agy-cli\``,
    `- **Conversation ID**: \`${input.conversationId}\``,
  ];
  if (input.projectPath) {
    lines.push(`- **Workspace**: \`${input.projectPath}\``);
  }
  if (input.modelsUsed.length > 0) {
    lines.push(`- **Models**: ${input.modelsUsed.map((m) => `\`${m}\``).join(", ")}`);
  }
  lines.push(`- **Captured Turns**: ${input.turns.length}`);

  const userTurns = input.turns.filter((t) => t.role === "user" && t.content.trim().length > 0);
  if (userTurns.length > 0) {
    lines.push("", "## User Requests");
    for (const u of userTurns.slice(-10)) {
      const compact = u.content.replace(/\s+/g, " ").trim();
      lines.push(`- [#${String(u.sequence ?? 0).padStart(4, "0")}] ${compact.slice(0, 240)}`);
    }
  }

  if (input.artifacts.length > 0) {
    lines.push("", "## Artifacts");
    for (const art of input.artifacts) {
      lines.push(`- \`${art.relativeName}\` (${art.content.byteLength} B)`);
    }
  }

  lines.push("");
  return lines.join("\n");
}

function collectAgyCliNativeMirror(
  agyCliDir: string,
  conversationId: string,
  dbRow?: AntigravitySummaryRow,
): ExportedArtifact[] {
  const safeId = sanitizeConversationId(conversationId);
  const mirrorArtifacts: ExportedArtifact[] = [];
  const dbPath = join(agyCliDir, "conversations", `${safeId}.db`);
  const pbPath = join(agyCliDir, "conversations", `${safeId}.pb`);

  let capturedPrimary = false;
  if (existsSync(dbPath)) {
    const cleanDbBytes = trySnapshotSqliteConversationDb(dbPath);
    if (cleanDbBytes) {
      mirrorArtifacts.push({
        relativeName: AGY_CLI_NATIVE_DB_KEY,
        content: cleanDbBytes,
        mimeType: "application/vnd.sqlite3",
      });
      capturedPrimary = true;
    }
  }

  if (!capturedPrimary && existsSync(pbPath)) {
    mirrorArtifacts.push({
      relativeName: AGY_CLI_NATIVE_PB_KEY,
      content: new Uint8Array(readFileSync(pbPath)),
      mimeType: "application/octet-stream",
    });
  }

  if (dbRow) {
    mirrorArtifacts.push({
      relativeName: AGY_CLI_NATIVE_SUMMARY_KEY,
      content: new TextEncoder().encode(`${JSON.stringify(dbRow, null, 2)}\n`),
      mimeType: "application/json",
    });
  }

  const logsDir = join(agyCliDir, "brain", safeId, ".system_generated", "logs");
  const transcriptPath = join(logsDir, "transcript.jsonl");
  if (existsSync(transcriptPath)) {
    mirrorArtifacts.push({
      relativeName: AGY_CLI_NATIVE_TRANSCRIPT_KEY,
      content: new Uint8Array(readFileSync(transcriptPath)),
      mimeType: "application/x-ndjson",
    });
  }

  const transcriptFullPath = join(logsDir, "transcript_full.jsonl");
  if (existsSync(transcriptFullPath)) {
    mirrorArtifacts.push({
      relativeName: AGY_CLI_NATIVE_TRANSCRIPT_FULL_KEY,
      content: new Uint8Array(readFileSync(transcriptFullPath)),
      mimeType: "application/x-ndjson",
    });
  }

  return mirrorArtifacts;
}

function serializeTurnsToAntigravityJsonl(turns: Turn[]): string {
  const lines: string[] = [];
  let stepIndex = 0;

  for (const turn of turns) {
    if (turn.role === "user") {
      lines.push(
        JSON.stringify({
          step_index: stepIndex,
          source: "USER_EXPLICIT",
          type: "USER_INPUT",
          status: "DONE",
          created_at: turn.createdAt,
          content: `<USER_REQUEST>\n${turn.content}\n</USER_REQUEST>`,
        }),
      );
      stepIndex += 1;
      continue;
    }

    if (turn.role === "assistant") {
      const record: Record<string, unknown> = {
        step_index: stepIndex,
        source: "MODEL",
        type: "PLANNER_RESPONSE",
        status: turn.status === "error" ? "ERROR" : turn.status === "cancelled" ? "CANCELLED" : "DONE",
        created_at: turn.createdAt,
        content: turn.content,
      };
      if (turn.model) {
        record.model = turn.model;
      }
      if (turn.thinking) {
        record.thinking = turn.thinking;
      }
      if (turn.toolCalls && turn.toolCalls.length > 0) {
        record.tool_calls = turn.toolCalls.map((tc) => ({
          ...(tc.id ? { id: tc.id } : {}),
          name: tc.name,
          args:
            tc.arguments && typeof tc.arguments === "object" && !Array.isArray(tc.arguments)
              ? tc.arguments
              : tc.arguments !== undefined
                ? { value: tc.arguments }
                : {},
        }));
      }
      if (turn.usage) {
        if (turn.usage.inputTokens !== undefined) record.input_tokens = turn.usage.inputTokens;
        if (turn.usage.outputTokens !== undefined) record.output_tokens = turn.usage.outputTokens;
        if (turn.usage.cacheReadTokens !== undefined) {
          record.cache_read_tokens = turn.usage.cacheReadTokens;
        }
      }
      lines.push(JSON.stringify(record));
      stepIndex += 1;
      continue;
    }

    if (turn.type === "checkpoint") {
      lines.push(
        JSON.stringify({
          step_index: stepIndex,
          source: "SYSTEM",
          type: "CHECKPOINT",
          status: "DONE",
          created_at: turn.createdAt,
          content: turn.content,
        }),
      );
      stepIndex += 1;
    }
  }

  return `${lines.join("\n")}\n`;
}

function backupSummariesDb(agyCliDir: string, dbPath: string): string | undefined {
  return backupFileWithSidecars(agyCliDir, dbPath, "conversation_summaries", ".db");
}

function upsertAgyCliSummaryRow(
  dbPath: string,
  row: {
    conversationId: string;
    title: string;
    preview: string;
    stepCount: number;
    lastModifiedTime: string;
    workspaceUris: string;
    status: string;
    projectId: string;
    parentConversationId: string;
    nestingDepth: number;
  },
): void {
  mkdirSync(dirname(dbPath), { recursive: true });
  const db = new Database(dbPath);
  try {
    db.exec("PRAGMA busy_timeout = 3000;");
    db.exec(`
      CREATE TABLE IF NOT EXISTS conversation_summaries (
        conversation_id text PRIMARY KEY,
        title text NOT NULL DEFAULT "",
        preview text NOT NULL DEFAULT "",
        step_count integer NOT NULL DEFAULT 0,
        last_modified_time datetime NOT NULL,
        workspace_uris text NOT NULL,
        status text NOT NULL DEFAULT "",
        source text NOT NULL DEFAULT "",
        project_id text NOT NULL DEFAULT "",
        agent_name text NOT NULL DEFAULT "",
        parent_conversation_id text NOT NULL DEFAULT "",
        nesting_depth integer NOT NULL DEFAULT 0
      );
    `);

    const tableInfo = db
      .query<{ name: string }, []>("PRAGMA table_info(conversation_summaries)")
      .all();
    const existingCols = new Set(tableInfo.map((c) => c.name));

    const formattedTime = formatSqliteTimestamp(row.lastModifiedTime);
    const valuesByCol: Record<string, string | number> = {
      conversation_id: row.conversationId,
      title: row.title,
      preview: row.preview,
      step_count: row.stepCount,
      last_modified_time: formattedTime,
      last_user_input_time: formattedTime,
      workspace_uris: row.workspaceUris,
      status: row.status,
      project_id: row.projectId,
      parent_conversation_id: row.parentConversationId,
      nesting_depth: row.nestingDepth,
    };

    const cols = Object.keys(valuesByCol).filter((col) => existingCols.has(col));
    const placeholders = cols.map(() => "?").join(", ");
    const updates = cols
      .filter((col) => col !== "conversation_id")
      .map((col) => `${col} = excluded.${col}`)
      .join(", ");
    const params = cols.map((col) => valuesByCol[col]!);

    const sql =
      updates.length > 0
        ? `INSERT INTO conversation_summaries (${cols.join(", ")}) VALUES (${placeholders}) ON CONFLICT(conversation_id) DO UPDATE SET ${updates}`
        : `INSERT OR IGNORE INTO conversation_summaries (${cols.join(", ")}) VALUES (${placeholders})`;

    db.query(sql).run(...params);
  } finally {
    db.close();
  }
}

export function buildAgyCliResumeCommand(
  conversationId: string,
  targetProjectPath?: string | null,
): string {
  const safeId = sanitizeConversationId(conversationId);
  if (targetProjectPath) {
    return `cd ${JSON.stringify(resolve(targetProjectPath))} && agy --resume ${safeId}`;
  }
  return `agy --resume ${safeId}`;
}

export function buildAgyCliPromptCommand(
  handoffPath: string,
  targetProjectPath?: string | null,
): string {
  const quotedPath = JSON.stringify(handoffPath);
  const promptExpr = `$(cat ${quotedPath})`;
  if (targetProjectPath) {
    return `cd ${JSON.stringify(resolve(targetProjectPath))} && agy -i "${promptExpr}"`;
  }
  return `agy -i "${promptExpr}"`;
}

export class AgyCliAdapter implements HarnessAdapter {
  readonly id = "agy-cli" as const;
  readonly displayName = "Antigravity CLI (agy)";

  readonly agyCliDir: string;
  readonly brainDir: string;
  readonly conversationsDir: string;
  private readonly localBinAgyPath: string;

  constructor(options?: AgyCliAdapterOptions) {
    const baseHome = options?.homeDir ?? homedir();
    const envCliHome = options?.env?.ANTIGRAVITY_CLI_HOME?.trim();
    this.agyCliDir =
      options?.agyCliDir ??
      (envCliHome && envCliHome.length > 0
        ? resolve(envCliHome)
        : join(baseHome, ".gemini", "antigravity-cli"));
    this.brainDir = join(this.agyCliDir, "brain");
    this.conversationsDir = join(this.agyCliDir, "conversations");
    this.localBinAgyPath = join(baseHome, ".local", "bin", "agy");
  }

  async detect(): Promise<HarnessDetectionResult> {
    if (existsSync(this.brainDir)) {
      return {
        harness: this.id,
        displayName: this.displayName,
        detected: true,
        dataDir: this.brainDir,
      };
    }
    if (existsSync(this.conversationsDir)) {
      return {
        harness: this.id,
        displayName: this.displayName,
        detected: true,
        dataDir: this.conversationsDir,
      };
    }
    if (existsSync(this.agyCliDir)) {
      return {
        harness: this.id,
        displayName: this.displayName,
        detected: true,
        dataDir: this.agyCliDir,
      };
    }
    if (existsSync(this.localBinAgyPath)) {
      return {
        harness: this.id,
        displayName: this.displayName,
        detected: true,
        dataDir: this.agyCliDir,
        details: `Detected agy binary at ${this.localBinAgyPath}`,
      };
    }
    return {
      harness: this.id,
      displayName: this.displayName,
      detected: false,
      dataDir: null,
    };
  }

  async listSessions(filter?: ListSessionsFilter): Promise<RawHarnessSessionSummary[]> {
    const dbRows = readAgyCliSummaries(this.agyCliDir);
    const dbMap = new Map<string, AntigravitySummaryRow>();
    for (const row of dbRows) {
      dbMap.set(row.conversationId, row);
    }

    const brainDirs = listBrainConversationDirs(this.agyCliDir);
    const brainMap = new Map<string, (typeof brainDirs)[number]>();
    for (const b of brainDirs) {
      brainMap.set(b.conversationId, b);
    }

    const lastConvWorkspaces = readLastConversationsById(this.agyCliDir);
    const convMetadata = readConversationMetadataMap(this.agyCliDir);

    const convFileIds = new Set<string>();
    if (existsSync(this.conversationsDir)) {
      for (const entry of readdirSync(this.conversationsDir, { withFileTypes: true })) {
        if (!entry.isFile()) continue;
        if (entry.name.endsWith(".db")) {
          convFileIds.add(basename(entry.name, ".db"));
        } else if (entry.name.endsWith(".pb")) {
          convFileIds.add(basename(entry.name, ".pb"));
        }
      }
    }

    const allIds = new Set<string>([...dbMap.keys(), ...brainMap.keys(), ...convFileIds]);
    const summaries: RawHarnessSessionSummary[] = [];

    for (const convId of allIds) {
      const dbRow = dbMap.get(convId);
      const brainInfo = brainMap.get(convId);
      const metaEntry = convMetadata.get(convId);

      if (!filter?.includeSubagents) {
        if (
          (dbRow && (dbRow.nestingDepth > 0 || dbRow.parentConversationId.trim().length > 0)) ||
          metaEntry?.isInternal
        ) {
          continue;
        }
      }

      const hasTranscript = Boolean(brainInfo?.transcriptPath);
      if (!hasTranscript && (!dbRow || dbRow.stepCount === 0)) {
        continue;
      }

      const workspacePaths =
        dbRow && dbRow.workspacePaths.length > 0
          ? dbRow.workspacePaths
          : (lastConvWorkspaces.get(convId) ?? []);

      if (filter?.projectPath) {
        if (workspacePaths.length === 0 || !pathsMatchProject(workspacePaths, filter.projectPath)) {
          continue;
        }
      }

      let fallbackPrompt: string | null = null;
      if ((!dbRow?.title || !dbRow.title.trim()) && brainInfo?.dirPath) {
        const parsed = parseAntigravityTranscriptFiles(brainInfo.dirPath, {
          conversationId: convId,
        });
        fallbackPrompt = parsed.firstUserPrompt;
      }

      const title = deriveAgyCliTitle(dbRow, fallbackPrompt, convId);
      const convDbPath = join(this.conversationsDir, `${convId}.db`);
      const convDbWalPath = `${convDbPath}-wal`;
      const pbPath = join(this.conversationsDir, `${convId}.pb`);
      let convFileMtimeMs: number | null = null;
      for (const candidate of [convDbPath, convDbWalPath, pbPath]) {
        if (existsSync(candidate)) {
          const m = statSync(candidate).mtimeMs;
          if (convFileMtimeMs === null || m > convFileMtimeMs) {
            convFileMtimeMs = m;
          }
        }
      }
      const convFileMtimeIso =
        convFileMtimeMs !== null ? new Date(convFileMtimeMs).toISOString() : null;

      summaries.push({
        harness: "agy-cli",
        conversationId: convId,
        title,
        projectPath: workspacePaths[0] ?? null,
        workspacePaths,
        updatedAt:
          dbRow?.lastModifiedTime ??
          metaEntry?.lastModifiedTime ??
          brainInfo?.mtimeIso ??
          convFileMtimeIso ??
          new Date().toISOString(),
        stepCount: dbRow?.stepCount,
        status: dbRow?.status,
        harnessProjectId:
          dbRow?.projectId && dbRow.projectId !== "outside-of-project" ? dbRow.projectId : null,
        parentConversationId: dbRow?.parentConversationId || null,
        hasTranscript,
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
    const brainConvDir = join(this.brainDir, conversationId);
    const convDbPath = join(this.conversationsDir, `${conversationId}.db`);
    const pbPath = join(this.conversationsDir, `${conversationId}.pb`);
    const dbRows = readAgyCliSummaries(this.agyCliDir);
    const dbRow = dbRows.find((r) => r.conversationId === conversationId);
    const lastConvWorkspaces = readLastConversationsById(this.agyCliDir);

    if (!existsSync(brainConvDir) && !dbRow && !existsSync(convDbPath) && !existsSync(pbPath)) {
      throw new Error(
        `Antigravity CLI conversation "${conversationId}" not found under ${this.agyCliDir}.`,
      );
    }

    const parsedTranscript = parseAntigravityTranscriptFiles(brainConvDir, {
      conversationId,
      includeToolResults: options?.includeToolResults,
      includeSystemMessages: options?.includeSystemMessages,
    });

    const turns: AppendTurnInput[] = parsedTranscript.turns.map((turn, idx) => ({
      ...turn,
      id: sha256Hex(
        JSON.stringify({
          harness: "agy-cli",
          conversationId,
          stepIndex: turn.stepIndex ?? null,
          sequence: turn.sequence ?? idx + 1,
          createdAt: turn.createdAt,
        }),
      ).slice(0, 16),
      sourceHarness: "agy-cli",
    }));

    const userArtifacts = collectAntigravityArtifacts(brainConvDir);
    const nativeMirrorArtifacts = collectAgyCliNativeMirror(this.agyCliDir, conversationId, dbRow);
    const artifacts = [...userArtifacts, ...nativeMirrorArtifacts];

    const workspacePaths =
      dbRow && dbRow.workspacePaths.length > 0
        ? dbRow.workspacePaths
        : (lastConvWorkspaces.get(conversationId) ?? []);
    const projectPath = workspacePaths[0] ?? null;
    const title = deriveAgyCliTitle(dbRow, parsedTranscript.firstUserPrompt, conversationId);

    const contextMarkdown = synthesizeAgyCliContext({
      title,
      conversationId,
      projectPath,
      turns,
      modelsUsed: parsedTranscript.modelsUsed,
      artifacts: userArtifacts,
    });

    const now = new Date().toISOString();
    const createdAt = parsedTranscript.firstTimestamp ?? dbRow?.lastModifiedTime ?? now;
    const updatedAt = dbRow?.lastModifiedTime ?? parsedTranscript.lastTimestamp ?? now;

    const metadata: Record<string, unknown> = {};
    if (dbRow?.projectId) {
      metadata.antigravityProjectId = dbRow.projectId;
    }
    if (dbRow?.status) {
      metadata.antigravityStatus = dbRow.status;
    }
    if (parsedTranscript.modelsUsed.length > 0) {
      metadata.modelsUsed = parsedTranscript.modelsUsed;
    }

    return {
      meta: {
        title,
        sourceHarness: "agy-cli",
        sourceConversationId: conversationId,
        codeCommitSha: null,
        codeBranch: null,
        tags: ["agy-cli"],
        metadata: Object.keys(metadata).length > 0 ? metadata : undefined,
        createdAt,
        updatedAt,
      },
      projectPath,
      turns,
      artifacts,
      contextMarkdown,
    };
  }

  async restoreSession(
    snapshot: HistoricalSessionSnapshot,
    options: RestoreSessionOptions,
  ): Promise<RestoreSessionResult> {
    const handoffBundle = materializeHandoffBundle(options.paths, snapshot, {
      outDir: options.outDir,
      targetHarness: "agy-cli",
    });

    const targetCwd = resolve(options.targetProjectPath ?? process.cwd());
    const requestedMode = options.mode ?? "auto";
    const promptLaunch = buildAgyCliPromptCommand(handoffBundle.handoffPath, targetCwd);

    if (requestedMode === "handoff" || options.dryRun) {
      return {
        harness: "agy-cli",
        mode: "handoff",
        handoffBundle,
        launchCommand: promptLaunch,
        instructions: [
          `Materialized Antigravity CLI handoff bundle at: ${handoffBundle.handoffPath}`,
          `Continue interactively in agy CLI: ${promptLaunch}`,
        ].join("\n"),
      };
    }

    if (requestedMode === "agy-cli") {
      return {
        harness: "agy-cli",
        mode: "agy-cli",
        handoffBundle,
        launchCommand: promptLaunch,
        instructions: [
          `Handoff bundle ready at: ${handoffBundle.handoffPath}`,
          `Launch Antigravity CLI with:`,
          `  ${promptLaunch}`,
        ].join("\n"),
      };
    }

    const dbArtifact =
      snapshot.artifacts.find((a) => a.relativeName === AGY_CLI_NATIVE_DB_KEY) ??
      snapshot.artifacts.find((a) => a.relativeName === ANTIGRAVITY_NATIVE_DB_KEY);
    const pbArtifact =
      snapshot.artifacts.find((a) => a.relativeName === AGY_CLI_NATIVE_PB_KEY) ??
      snapshot.artifacts.find((a) => a.relativeName === ANTIGRAVITY_NATIVE_PB_KEY);
    const nativeArtifact = dbArtifact ?? pbArtifact;
    const nativeKind: "db" | "pb" = dbArtifact ? "db" : "pb";

    if (nativeArtifact && (nativeArtifact.content === null || nativeArtifact.missingBlob)) {
      throw new Error(
        `Native Antigravity CLI .${nativeKind} blob for "${snapshot.meta.slug}" is not cached locally yet. Run "huma pull" first.`,
      );
    }
    if (nativeArtifact?.content && nativeKind === "db" && !isValidSqliteBytes(nativeArtifact.content)) {
      throw new Error(
        `Native Antigravity CLI .db mirror for "${snapshot.meta.slug}" is not a valid SQLite database.`,
      );
    }

    let savedSummary: Partial<AntigravitySummaryRow> | null = null;
    const summaryArtifact =
      snapshot.artifacts.find((a) => a.relativeName === AGY_CLI_NATIVE_SUMMARY_KEY) ??
      snapshot.artifacts.find((a) => a.relativeName === ANTIGRAVITY_NATIVE_SUMMARY_KEY);
    if (summaryArtifact?.content) {
      try {
        savedSummary = JSON.parse(
          new TextDecoder("utf-8").decode(summaryArtifact.content),
        ) as Partial<AntigravitySummaryRow>;
      } catch {
        savedSummary = null;
      }
    }

    const safeSavedId =
      typeof savedSummary?.conversationId === "string" &&
      SAFE_CONVERSATION_ID_REGEX.test(savedSummary.conversationId.trim()) &&
      !savedSummary.conversationId.includes("..")
        ? savedSummary.conversationId.trim()
        : null;
    const canReuseSourceId =
      (snapshot.meta.sourceHarness === "agy-cli" ||
        snapshot.meta.sourceHarness === "antigravity") &&
      typeof snapshot.meta.sourceConversationId === "string" &&
      SAFE_CONVERSATION_ID_REGEX.test(snapshot.meta.sourceConversationId.trim()) &&
      !snapshot.meta.sourceConversationId.includes("..");
    const rawConvId =
      safeSavedId ?? (canReuseSourceId ? snapshot.meta.sourceConversationId!.trim() : randomUUID());
    const conversationId = sanitizeConversationId(rawConvId);

    const targetConvPath = join(this.conversationsDir, `${conversationId}.${nativeKind}`);
    const brainConvDir = join(this.brainDir, conversationId);
    const logsDir = join(brainConvDir, ".system_generated", "logs");
    const transcriptPath = join(logsDir, "transcript.jsonl");

    if (nativeArtifact?.content) {
      if (existsSync(targetConvPath) && !options.force) {
        const matchesExisting =
          nativeKind === "db"
            ? sqliteDbContentEquals(targetConvPath, nativeArtifact.content)
            : bytesEqual(new Uint8Array(readFileSync(targetConvPath)), nativeArtifact.content);
        if (!matchesExisting) {
          throw new Error(
            `Antigravity CLI conversation file "${targetConvPath}" already exists with different content. Pass --force to overwrite it safely.`,
          );
        }
      }
    } else if (existsSync(transcriptPath) && !options.force) {
      throw new Error(
        `Antigravity CLI transcript already exists at "${transcriptPath}". Pass --force to overwrite it safely.`,
      );
    }

    const summariesDbPath = join(this.agyCliDir, "conversation_summaries.db");
    const summariesBackupPath = backupSummariesDb(this.agyCliDir, summariesDbPath);
    const convBackupPath = nativeArtifact?.content
      ? backupFileWithSidecars(
          this.agyCliDir,
          targetConvPath,
          `conversation-${conversationId}`,
          `.${nativeKind}`,
        )
      : undefined;
    const backupPath = summariesBackupPath ?? convBackupPath;

    if (nativeArtifact?.content) {
      writeFileAtomic(targetConvPath, nativeArtifact.content);
      if (nativeKind === "db") {
        removeSqliteSidecars(targetConvPath);
      }
    }

    mkdirSync(brainConvDir, { recursive: true });
    let wroteMirroredTranscript = false;

    for (const art of snapshot.artifacts) {
      if (art.content === null || art.missingBlob) continue;
      const safeRel = posix.normalize(art.relativeName.replace(/\\/g, "/").replace(/^\/+/, ""));
      if (!safeRel || safeRel === "." || safeRel === ".." || safeRel.startsWith("../") || safeRel.includes("\0")) {
        continue;
      }

      if (
        safeRel === AGY_CLI_NATIVE_TRANSCRIPT_KEY ||
        safeRel === ANTIGRAVITY_NATIVE_TRANSCRIPT_KEY
      ) {
        writeFileAtomic(transcriptPath, art.content);
        wroteMirroredTranscript = true;
        continue;
      }
      if (
        safeRel === AGY_CLI_NATIVE_TRANSCRIPT_FULL_KEY ||
        safeRel === ANTIGRAVITY_NATIVE_TRANSCRIPT_FULL_KEY
      ) {
        writeFileAtomic(join(logsDir, "transcript_full.jsonl"), art.content);
        continue;
      }
      if (safeRel === ".huma-native" || safeRel.startsWith(".huma-native/")) {
        continue;
      }

      writeFileAtomic(join(brainConvDir, ...safeRel.split("/")), art.content);
    }

    if (!wroteMirroredTranscript) {
      writeFileAtomic(transcriptPath, serializeTurnsToAntigravityJsonl(snapshot.turns));
    }

    const workspaceUris = JSON.stringify([pathToFileURL(targetCwd).toString()]);
    const firstUserTurn = snapshot.turns.find((t) => t.role === "user");
    const preview =
      savedSummary?.preview ||
      (firstUserTurn ? firstUserTurn.content.replace(/\s+/g, " ").trim().slice(0, 140) : "");

    upsertAgyCliSummaryRow(summariesDbPath, {
      conversationId,
      title: savedSummary?.title || snapshot.meta.title,
      preview,
      stepCount: savedSummary?.stepCount ?? snapshot.turns.length,
      lastModifiedTime: savedSummary?.lastModifiedTime ?? snapshot.meta.updatedAt,
      workspaceUris,
      status: savedSummary?.status || "CASCADE_RUN_STATUS_IDLE",
      projectId: options.projectId ?? savedSummary?.projectId ?? "default-cli-project",
      parentConversationId: savedSummary?.parentConversationId ?? "",
      nestingDepth: savedSummary?.nestingDepth ?? 0,
    });

    updateLastConversationsCache(this.agyCliDir, targetCwd, conversationId);

    const hasNativeMirror = Boolean(nativeArtifact?.content);
    const launchCommand = hasNativeMirror
      ? buildAgyCliResumeCommand(conversationId, targetCwd)
      : promptLaunch;
    const nativePath = hasNativeMirror ? targetConvPath : transcriptPath;

    return {
      harness: "agy-cli",
      mode: "native",
      conversationId,
      nativePath,
      backupPath,
      handoffBundle,
      launchCommand,
      instructions: [
        `Restored Antigravity CLI session "${snapshot.meta.title}" (${conversationId}) to ${this.agyCliDir}`,
        `  Native Path: ${nativePath}`,
        ...(summariesBackupPath ? [`  DB Backup:   ${summariesBackupPath}`] : []),
        ...(convBackupPath ? [`  Conv Backup: ${convBackupPath}`] : []),
        `  Resume CLI:  ${launchCommand}`,
      ].join("\n"),
    };
  }
}

export function createAgyCliAdapter(options?: AgyCliAdapterOptions): AgyCliAdapter {
  return new AgyCliAdapter(options);
}
