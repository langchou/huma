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

export interface PiDesktopAdapterOptions {
  homeDir?: string;
  piDesktopDir?: string;
}

export interface PiDesktopSessionRow {
  id: string;
  title: string;
  projectId: number | null;
  projectPath: string | null;
  providerId: string | null;
  modelId: string | null;
  mode: string;
  thinkingLevel: string;
  permissionMode: string;
  lastSeq: number;
  createdAtIso: string;
  updatedAtIso: string;
}

interface RawPiDesktopTurnRow {
  id: string;
  session_id: string;
  status: string;
  provider_id: string | null;
  model_id: string | null;
  error_code: string | null;
  input_tokens: number;
  output_tokens: number;
  usage_json: string | null;
  started_at: number;
  ended_at: number | null;
}

interface RawPiDesktopMessageRow {
  id: string;
  session_id: string;
  turn_id: string | null;
  seq: number;
  role: string;
  tool_name: string | null;
  is_error: number;
  text: string | null;
  created_at: number;
}

interface PiDesktopDbSnapshot {
  sessions: PiDesktopSessionRow[];
  turnsBySession: Map<string, RawPiDesktopTurnRow[]>;
  messagesBySession: Map<string, RawPiDesktopMessageRow[]>;
}

interface RawPiDesktopBlock {
  type?: string;
  text?: string;
  thinking?: string;
  id?: string;
  name?: string;
  arguments?: unknown;
  input?: unknown;
}

interface RawPiDesktopJsonlEntry {
  type?: string;
  schema?: number;
  version?: number;
  sessionId?: string;
  id?: string;
  parentId?: string | null;
  turnId?: string;
  seq?: number;
  createdAt?: string | number;
  timestamp?: string | number;
  cwd?: string;
  projectPath?: string;
  name?: string;
  title?: string;
  role?: string;
  text?: string;
  thinking?: string;
  content?: string | RawPiDesktopBlock[];
  model?: string;
  modelId?: string;
  provider?: string;
  toolName?: string;
  toolCallId?: string;
  isError?: boolean;
  toolCalls?: Array<{
    id?: string;
    name?: string;
    arguments?: unknown;
    output?: unknown;
    error?: string | null;
  }>;
  usage?: {
    input?: number;
    output?: number;
    cacheRead?: number;
    totalTokens?: number;
    inputTokens?: number;
    outputTokens?: number;
    cacheReadTokens?: number;
  };
  message?: {
    role?: string;
    content?: string | RawPiDesktopBlock[];
    provider?: string;
    model?: string;
    stopReason?: string;
    toolCallId?: string;
    toolName?: string;
    isError?: boolean;
    timestamp?: number | string;
    usage?: {
      input?: number;
      output?: number;
      cacheRead?: number;
      totalTokens?: number;
    };
  };
}

const UUID_REGEX = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

function resolveDefaultPiDesktopDir(baseHome: string): string {
  const candidates = [
    join(baseHome, ".pi-desktop"),
    join(baseHome, "Library", "Application Support", "pi-desktop"),
    join(baseHome, "Library", "Application Support", "Pi Desktop"),
    join(baseHome, ".config", "pi-desktop"),
  ];
  for (const candidate of candidates) {
    if (existsSync(candidate)) {
      return candidate;
    }
  }
  return candidates[0]!;
}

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

function normalizeTimestamp(raw: unknown): string | null {
  if (typeof raw === "number" && Number.isFinite(raw)) {
    const ms = raw < 1e11 ? raw * 1000 : raw;
    const d = new Date(ms);
    return Number.isNaN(d.getTime()) ? null : d.toISOString();
  }
  if (typeof raw === "string" && raw.trim().length > 0) {
    const trimmed = raw.trim();
    if (/^\d+$/.test(trimmed)) {
      const num = Number(trimmed);
      const ms = num < 1e11 ? num * 1000 : num;
      const d = new Date(ms);
      return Number.isNaN(d.getTime()) ? null : d.toISOString();
    }
    const d = new Date(trimmed);
    return Number.isNaN(d.getTime()) ? null : d.toISOString();
  }
  return null;
}

function toEpochMs(iso: string | null | undefined): number {
  if (!iso) return Date.now();
  const parsed = Date.parse(iso);
  return Number.isNaN(parsed) ? Date.now() : parsed;
}

function extractTextFromBlocks(val: unknown): string {
  if (typeof val === "string") return val;
  if (Array.isArray(val)) {
    return val
      .map((item) => {
        if (typeof item === "string") return item;
        if (item && typeof item === "object" && "text" in item && typeof item.text === "string") {
          return item.text;
        }
        return "";
      })
      .filter((s) => s.trim().length > 0)
      .join("\n\n");
  }
  return "";
}

function derivePiDesktopTitle(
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
  return `Pi Desktop Session ${sessionId.slice(0, 8)}`;
}

/**
 * Safely snapshots `~/.pi-desktop/pi.sqlite` (and optional WAL/SHM sidecars) into an
 * isolated temporary directory before opening. This avoids SQLITE_CANTOPEN on WAL-marked
 * databases when `-shm` is absent and never contends with a running Pi Desktop host process.
 */
export function readPiDesktopDatabase(piDesktopDir: string): PiDesktopDbSnapshot {
  const dbPath = join(piDesktopDir, "pi.sqlite");
  const empty: PiDesktopDbSnapshot = {
    sessions: [],
    turnsBySession: new Map(),
    messagesBySession: new Map(),
  };
  if (!existsSync(dbPath)) {
    return empty;
  }

  const snapshotDir = mkdtempSync(join(tmpdir(), "huma-pidesktop-db-"));
  try {
    const dstDb = join(snapshotDir, "pi.sqlite");
    copyFileSync(dbPath, dstDb);
    for (const suffix of ["-wal", "-shm"]) {
      const sidecar = `${dbPath}${suffix}`;
      if (existsSync(sidecar)) {
        copyFileSync(sidecar, `${dstDb}${suffix}`);
      }
    }

    const db = new Database(dstDb);
    try {
      db.exec("PRAGMA busy_timeout = 2000;");
      const tableNames = new Set(
        db
          .query<{ name: string }, []>("SELECT name FROM sqlite_master WHERE type = 'table'")
          .all()
          .map((r) => r.name),
      );

      const projectPathById = new Map<number, string>();
      if (tableNames.has("projects")) {
        const projRows = db
          .query<{ id: number; path: string }, []>("SELECT id, path FROM projects")
          .all();
        for (const p of projRows) {
          if (typeof p.id === "number" && typeof p.path === "string" && p.path.trim()) {
            projectPathById.set(p.id, p.path.trim());
          }
        }
      }

      const sessions: PiDesktopSessionRow[] = [];
      if (tableNames.has("sessions")) {
        const rawSessions = db
          .query<
            {
              id: string;
              title: string | null;
              project_id: number | null;
              provider_id: string | null;
              model_id: string | null;
              mode: string | null;
              thinking_level: string | null;
              permission_mode: string | null;
              last_seq: number | null;
              created_at: number | string;
              updated_at: number | string;
            },
            []
          >(
            `SELECT
              id,
              title,
              project_id,
              provider_id,
              model_id,
              mode,
              thinking_level,
              permission_mode,
              last_seq,
              created_at,
              updated_at
            FROM sessions
            ORDER BY updated_at DESC`,
          )
          .all();

        for (const row of rawSessions) {
          const projectId = typeof row.project_id === "number" ? row.project_id : null;
          const nowIso = new Date().toISOString();
          sessions.push({
            id: row.id,
            title: row.title ?? "",
            projectId,
            projectPath: projectId !== null ? (projectPathById.get(projectId) ?? null) : null,
            providerId: row.provider_id ?? null,
            modelId: row.model_id ?? null,
            mode: row.mode ?? "agent",
            thinkingLevel: row.thinking_level ?? "off",
            permissionMode: row.permission_mode ?? "inherit",
            lastSeq: Number(row.last_seq ?? 0),
            createdAtIso: normalizeTimestamp(row.created_at) ?? nowIso,
            updatedAtIso: normalizeTimestamp(row.updated_at) ?? nowIso,
          });
        }
      }

      const turnsBySession = new Map<string, RawPiDesktopTurnRow[]>();
      if (tableNames.has("turns")) {
        const rawTurns = db
          .query<RawPiDesktopTurnRow, []>(
            `SELECT
              id,
              session_id,
              status,
              provider_id,
              model_id,
              error_code,
              input_tokens,
              output_tokens,
              usage_json,
              started_at,
              ended_at
            FROM turns
            ORDER BY started_at ASC`,
          )
          .all();
        for (const t of rawTurns) {
          const list = turnsBySession.get(t.session_id) ?? [];
          list.push(t);
          turnsBySession.set(t.session_id, list);
        }
      }

      const messagesBySession = new Map<string, RawPiDesktopMessageRow[]>();
      if (tableNames.has("messages")) {
        const rawMessages = db
          .query<RawPiDesktopMessageRow, []>(
            `SELECT
              id,
              session_id,
              turn_id,
              seq,
              role,
              tool_name,
              is_error,
              text,
              created_at
            FROM messages
            ORDER BY seq ASC, created_at ASC`,
          )
          .all();
        for (const m of rawMessages) {
          const list = messagesBySession.get(m.session_id) ?? [];
          list.push(m);
          messagesBySession.set(m.session_id, list);
        }
      }

      return { sessions, turnsBySession, messagesBySession };
    } finally {
      db.close();
    }
  } catch {
    return empty;
  } finally {
    rmSync(snapshotDir, { recursive: true, force: true });
  }
}

function parsePiDesktopJsonlFile(
  filePath: string,
  options?: ExportSessionOptions,
): {
  sessionId: string;
  cwd: string | null;
  explicitTitle: string | null;
  turns: AppendTurnInput[];
  modelsUsed: string[];
  firstTimestamp: string | null;
  lastTimestamp: string | null;
} {
  const rawText = readFileSync(filePath, "utf-8");
  const lines = rawText.split(/\r?\n/);

  let sessionId = basename(filePath, ".jsonl");
  let cwd: string | null = null;
  let explicitTitle: string | null = null;
  let firstTimestamp: string | null = null;
  let lastTimestamp: string | null = null;

  const modelsSet = new Set<string>();
  const turns: AppendTurnInput[] = [];
  const toolCallsById = new Map<string, ToolCall>();
  let seq = 0;

  for (const line of lines) {
    const trimmed = line.trim();
    if (!trimmed) continue;

    let entry: RawPiDesktopJsonlEntry;
    try {
      entry = JSON.parse(trimmed) as RawPiDesktopJsonlEntry;
    } catch {
      continue;
    }

    const ts = normalizeTimestamp(
      entry.timestamp ?? entry.createdAt ?? entry.message?.timestamp,
    );
    if (ts) {
      if (!firstTimestamp) firstTimestamp = ts;
      lastTimestamp = ts;
    }

    if (entry.type === "session") {
      const headerId = entry.sessionId ?? entry.id;
      if (typeof headerId === "string" && headerId.trim()) {
        sessionId = headerId.trim();
      }
      const headerCwd = entry.cwd ?? entry.projectPath;
      if (typeof headerCwd === "string" && headerCwd.trim()) {
        cwd = headerCwd.trim();
      }
      if (typeof entry.title === "string" && entry.title.trim()) {
        explicitTitle = entry.title.trim();
      }
      continue;
    }

    if (entry.type === "session_info" && typeof entry.name === "string" && entry.name.trim()) {
      explicitTitle = entry.name.trim();
      continue;
    }

    // Format A: nested `message` envelope (Pi agent sidecar / dual-format JSONL)
    if (entry.type === "message" && entry.message && typeof entry.message === "object") {
      const msg = entry.message;
      const role = msg.role;

      if (role === "toolResult") {
        const outText = extractTextFromBlocks(msg.content).trim();
        if (typeof msg.toolCallId === "string" && toolCallsById.has(msg.toolCallId)) {
          const tc = toolCallsById.get(msg.toolCallId)!;
          if (msg.isError) tc.error = outText || "Tool error";
          else if (outText) tc.output = outText;
        }
        if (options?.includeToolResults && outText) {
          seq += 1;
          turns.push({
            sequence: seq,
            role: "tool",
            type: "tool_result",
            sourceHarness: "pi-desktop",
            createdAt: ts ?? new Date().toISOString(),
            status: msg.isError ? "error" : "completed",
            content: outText,
          });
        }
        continue;
      }

      if (role === "system") {
        if (options?.includeSystemMessages) {
          const sysText = extractTextFromBlocks(msg.content).trim();
          if (sysText) {
            seq += 1;
            turns.push({
              sequence: seq,
              role: "system",
              type: "message",
              sourceHarness: "pi-desktop",
              createdAt: ts ?? new Date().toISOString(),
              content: sysText,
            });
          }
        }
        continue;
      }

      if (role !== "user" && role !== "assistant") {
        continue;
      }

      const textParts: string[] = [];
      const thinkingParts: string[] = [];
      const toolCalls: ToolCall[] = [];

      if (typeof msg.content === "string") {
        if (msg.content.trim()) textParts.push(msg.content.trim());
      } else if (Array.isArray(msg.content)) {
        for (const block of msg.content) {
          if (!block || typeof block !== "object") continue;
          if (block.type === "text" && typeof block.text === "string" && block.text.trim()) {
            textParts.push(block.text.trim());
          } else if (
            block.type === "thinking" &&
            typeof block.thinking === "string" &&
            block.thinking.trim()
          ) {
            thinkingParts.push(block.thinking.trim());
          } else if (
            (block.type === "toolCall" || block.type === "tool_use") &&
            typeof block.name === "string" &&
            block.name.trim()
          ) {
            const tc: ToolCall = {
              id: typeof block.id === "string" ? block.id : undefined,
              name: block.name.trim(),
              arguments: block.arguments ?? block.input,
            };
            toolCalls.push(tc);
            if (tc.id) toolCallsById.set(tc.id, tc);
          }
        }
      }

      const content = textParts.join("\n\n").trim();
      const thinking = thinkingParts.length > 0 ? thinkingParts.join("\n\n") : null;
      if (!content && !thinking && toolCalls.length === 0) continue;

      const model =
        role === "assistant" && typeof msg.model === "string" && msg.model.trim()
          ? msg.model.trim()
          : null;
      if (model) modelsSet.add(model);

      let usage: TokenUsage | undefined;
      if (role === "assistant" && msg.usage) {
        const inputTokens = typeof msg.usage.input === "number" ? msg.usage.input : undefined;
        const outputTokens = typeof msg.usage.output === "number" ? msg.usage.output : undefined;
        const cacheReadTokens =
          typeof msg.usage.cacheRead === "number" ? msg.usage.cacheRead : undefined;
        if (inputTokens !== undefined || outputTokens !== undefined || cacheReadTokens !== undefined) {
          usage = {
            inputTokens,
            outputTokens,
            cacheReadTokens,
            totalTokens: msg.usage.totalTokens ?? (inputTokens ?? 0) + (outputTokens ?? 0),
          };
        }
      }

      const stopStatus: TurnStatus =
        msg.stopReason === "error"
          ? "error"
          : msg.stopReason === "aborted"
            ? "cancelled"
            : "completed";

      seq += 1;
      turns.push({
        sequence: seq,
        role,
        type: !content && toolCalls.length > 0 ? "tool_call" : "message",
        sourceHarness: "pi-desktop",
        createdAt: ts ?? new Date().toISOString(),
        model,
        status: role === "assistant" ? stopStatus : "completed",
        content:
          content ||
          (toolCalls.length > 0
            ? `[Tool calls: ${toolCalls.map((t) => t.name).join(", ")}]`
            : "[Thinking]"),
        thinking,
        toolCalls: toolCalls.length > 0 ? toolCalls : undefined,
        usage,
      });
      continue;
    }

    // Format B: top-level `schema: 1` Pi Desktop host-core message/tool event records
    if (entry.type === "message" || entry.type === "tool_call" || entry.type === "tool_result") {
      const role = entry.role;
      if (role === "tool" || role === "toolResult" || entry.type === "tool_result") {
        const outText = (entry.text ?? extractTextFromBlocks(entry.content)).trim();
        if (typeof entry.toolCallId === "string" && toolCallsById.has(entry.toolCallId)) {
          const tc = toolCallsById.get(entry.toolCallId)!;
          if (entry.isError) tc.error = outText || "Tool error";
          else if (outText) tc.output = outText;
        }
        if (options?.includeToolResults && outText) {
          seq += 1;
          turns.push({
            sequence: seq,
            role: "tool",
            type: "tool_result",
            sourceHarness: "pi-desktop",
            createdAt: ts ?? new Date().toISOString(),
            status: entry.isError ? "error" : "completed",
            content: outText,
          });
        }
        continue;
      }

      if (role !== "user" && role !== "assistant") continue;

      const content = (entry.text ?? extractTextFromBlocks(entry.content)).trim();
      const thinking =
        typeof entry.thinking === "string" && entry.thinking.trim()
          ? entry.thinking.trim()
          : null;
      const toolCalls: ToolCall[] = [];
      if (Array.isArray(entry.toolCalls)) {
        for (const rawTc of entry.toolCalls) {
          if (rawTc && typeof rawTc.name === "string" && rawTc.name.trim()) {
            const tc: ToolCall = {
              id: typeof rawTc.id === "string" ? rawTc.id : undefined,
              name: rawTc.name.trim(),
              arguments: rawTc.arguments,
              output: rawTc.output,
              error: rawTc.error ?? undefined,
            };
            toolCalls.push(tc);
            if (tc.id) toolCallsById.set(tc.id, tc);
          }
        }
      } else if (typeof entry.toolName === "string" && entry.toolName.trim()) {
        toolCalls.push({
          id: typeof entry.toolCallId === "string" ? entry.toolCallId : undefined,
          name: entry.toolName.trim(),
        });
      }

      if (!content && !thinking && toolCalls.length === 0) continue;

      const modelRaw = entry.model ?? entry.modelId;
      const model =
        role === "assistant" && typeof modelRaw === "string" && modelRaw.trim()
          ? modelRaw.trim()
          : null;
      if (model) modelsSet.add(model);

      let usage: TokenUsage | undefined;
      if (role === "assistant" && entry.usage) {
        const inputTokens = entry.usage.inputTokens ?? entry.usage.input;
        const outputTokens = entry.usage.outputTokens ?? entry.usage.output;
        const cacheReadTokens = entry.usage.cacheReadTokens ?? entry.usage.cacheRead;
        if (inputTokens !== undefined || outputTokens !== undefined || cacheReadTokens !== undefined) {
          usage = {
            inputTokens,
            outputTokens,
            cacheReadTokens,
            totalTokens: entry.usage.totalTokens ?? (inputTokens ?? 0) + (outputTokens ?? 0),
          };
        }
      }

      seq += 1;
      turns.push({
        sequence: seq,
        role,
        type: !content && toolCalls.length > 0 ? "tool_call" : "message",
        sourceHarness: "pi-desktop",
        createdAt: ts ?? new Date().toISOString(),
        model,
        status: entry.isError ? "error" : "completed",
        content:
          content ||
          (toolCalls.length > 0
            ? `[Tool calls: ${toolCalls.map((t) => t.name).join(", ")}]`
            : "[Thinking]"),
        thinking,
        toolCalls: toolCalls.length > 0 ? toolCalls : undefined,
        usage,
      });
    }
  }

  return {
    sessionId,
    cwd,
    explicitTitle,
    turns,
    modelsUsed: Array.from(modelsSet).sort(),
    firstTimestamp,
    lastTimestamp,
  };
}

function reconstructTurnsFromSqlite(
  messages: RawPiDesktopMessageRow[],
  dbTurns: RawPiDesktopTurnRow[],
  sessionModelId: string | null,
  options?: ExportSessionOptions,
): { turns: AppendTurnInput[]; modelsUsed: string[] } {
  const turnMap = new Map<string, RawPiDesktopTurnRow>();
  for (const t of dbTurns) {
    turnMap.set(t.id, t);
  }

  const turns: AppendTurnInput[] = [];
  const modelsSet = new Set<string>();
  let seq = 0;

  for (const m of messages) {
    const createdAt = normalizeTimestamp(m.created_at) ?? new Date().toISOString();
    const text = (m.text ?? "").trim();
    const linkedTurn = m.turn_id ? turnMap.get(m.turn_id) : undefined;

    if (m.role === "tool" || m.role === "toolResult") {
      if (options?.includeToolResults && text) {
        seq += 1;
        turns.push({
          sequence: seq,
          role: "tool",
          type: "tool_result",
          sourceHarness: "pi-desktop",
          createdAt,
          status: m.is_error ? "error" : "completed",
          content: text,
        });
      }
      continue;
    }

    if (m.role === "system") {
      if (options?.includeSystemMessages && text) {
        seq += 1;
        turns.push({
          sequence: seq,
          role: "system",
          type: "message",
          sourceHarness: "pi-desktop",
          createdAt,
          content: text,
        });
      }
      continue;
    }

    if (m.role !== "user" && m.role !== "assistant") continue;

    const toolCalls: ToolCall[] =
      m.tool_name && m.tool_name.trim() ? [{ name: m.tool_name.trim() }] : [];
    if (!text && toolCalls.length === 0) continue;

    const model =
      m.role === "assistant" ? (linkedTurn?.model_id ?? sessionModelId ?? null) : null;
    if (model) modelsSet.add(model);

    let usage: TokenUsage | undefined;
    if (
      m.role === "assistant" &&
      linkedTurn &&
      (linkedTurn.input_tokens > 0 || linkedTurn.output_tokens > 0)
    ) {
      usage = {
        inputTokens: linkedTurn.input_tokens,
        outputTokens: linkedTurn.output_tokens,
        totalTokens: linkedTurn.input_tokens + linkedTurn.output_tokens,
      };
    }

    seq += 1;
    turns.push({
      sequence: seq,
      role: m.role,
      type: !text && toolCalls.length > 0 ? "tool_call" : "message",
      sourceHarness: "pi-desktop",
      createdAt,
      model,
      status: m.is_error || linkedTurn?.status === "failed" ? "error" : "completed",
      content: text || `[Tool calls: ${toolCalls.map((tc) => tc.name).join(", ")}]`,
      toolCalls: toolCalls.length > 0 ? toolCalls : undefined,
      usage,
    });
  }

  return { turns, modelsUsed: Array.from(modelsSet).sort() };
}

function synthesizePiDesktopContext(params: {
  title: string;
  sessionId: string;
  projectPath: string | null;
  modelsUsed: string[];
  turns: AppendTurnInput[];
}): string {
  const lines: string[] = [
    `# ${params.title}`,
    "",
    `- **Source Harness**: \`pi-desktop\``,
    `- **Session ID**: \`${params.sessionId}\``,
  ];
  if (params.projectPath) {
    lines.push(`- **Workspace**: \`${params.projectPath}\``);
  }
  if (params.modelsUsed.length > 0) {
    lines.push(`- **Models**: ${params.modelsUsed.map((m) => `\`${m}\``).join(", ")}`);
  }
  lines.push(`- **Captured Turns**: ${params.turns.length}`);

  const userTurns = params.turns.filter((t) => t.role === "user" && t.content.trim().length > 0);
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

function backupPiDesktopDb(piDesktopDir: string, dbPath: string): string | undefined {
  if (!existsSync(dbPath)) return undefined;
  const backupsDir = join(piDesktopDir, ".huma-backups");
  mkdirSync(backupsDir, { recursive: true });
  const stamp = new Date().toISOString().replace(/[:.]/g, "-");
  const backupPath = join(backupsDir, `pi.${stamp}.sqlite`);
  copyFileSync(dbPath, backupPath);
  for (const suffix of ["-wal", "-shm"]) {
    const sidecar = `${dbPath}${suffix}`;
    if (existsSync(sidecar)) {
      copyFileSync(sidecar, `${backupPath}${suffix}`);
    }
  }
  return backupPath;
}

function isSyntheticToolPlaceholder(content: string, toolCalls: ToolCall[] | undefined): boolean {
  if (!toolCalls || toolCalls.length === 0) return false;
  return /^\[Tool calls?:\s*.*\]$/.test(content.trim()) || content.trim() === "[Thinking]";
}

function writePiDesktopNativeSession(params: {
  piDesktopDir: string;
  sessionId: string;
  targetCwd: string;
  snapshot: HistoricalSessionSnapshot;
}): { jsonlPath: string; backupPath?: string } {
  const { piDesktopDir, sessionId, targetCwd, snapshot } = params;
  const dbPath = join(piDesktopDir, "pi.sqlite");
  const sessionsDir = join(piDesktopDir, "sessions");
  const jsonlPath = join(sessionsDir, `${sessionId}.jsonl`);

  const backupPath = backupPiDesktopDb(piDesktopDir, dbPath);

  const createdAtIso = snapshot.meta.createdAt || new Date().toISOString();
  const updatedAtIso = snapshot.meta.updatedAt || createdAtIso;
  const createdAtMs = toEpochMs(createdAtIso);
  const updatedAtMs = toEpochMs(updatedAtIso);

  const jsonlLines: string[] = [
    JSON.stringify({
      type: "session",
      createdAt: createdAtIso,
      schema: 1,
      sessionId,
      cwd: targetCwd,
    }),
  ];

  interface PendingTurnRow {
    id: string;
    status: string;
    modelId: string | null;
    inputTokens: number;
    outputTokens: number;
    startedAt: number;
    endedAt: number;
  }

  interface PendingMessageRow {
    id: string;
    turnId: string | null;
    seq: number;
    role: string;
    toolName: string | null;
    isError: number;
    text: string;
    createdAt: number;
  }

  const dbTurns: PendingTurnRow[] = [];
  const dbMessages: PendingMessageRow[] = [];
  let prevEntryId: string | null = null;
  let seqCounter = 0;
  let activeTurnId: string | null = null;
  let lastModelId: string | null = null;
  let hasThinking = false;

  for (const turn of snapshot.turns) {
    if (turn.role !== "user" && turn.role !== "assistant") {
      continue;
    }

    const tsMs = toEpochMs(turn.createdAt);
    const msgId = randomUUID();

    if (turn.role === "user") {
      activeTurnId = randomUUID();
      seqCounter += 1;
      jsonlLines.push(
        JSON.stringify({
          type: "message",
          id: msgId,
          parentId: prevEntryId,
          sessionId,
          turnId: activeTurnId,
          seq: seqCounter,
          timestamp: turn.createdAt,
          role: "user",
          text: turn.content,
          message: {
            role: "user",
            content: [{ type: "text", text: turn.content }],
            timestamp: tsMs,
          },
        }),
      );
      prevEntryId = msgId;

      dbTurns.push({
        id: activeTurnId,
        status: "completed",
        modelId: null,
        inputTokens: 0,
        outputTokens: 0,
        startedAt: tsMs,
        endedAt: tsMs,
      });

      dbMessages.push({
        id: msgId,
        turnId: activeTurnId,
        seq: seqCounter,
        role: "user",
        toolName: null,
        isError: 0,
        text: turn.content,
        createdAt: tsMs,
      });
      continue;
    }

    // Assistant turn
    const turnRowId = activeTurnId ?? randomUUID();
    if (!activeTurnId) {
      dbTurns.push({
        id: turnRowId,
        status: turn.status === "error" ? "failed" : "completed",
        modelId: turn.model ?? null,
        inputTokens: turn.usage?.inputTokens ?? 0,
        outputTokens: turn.usage?.outputTokens ?? 0,
        startedAt: tsMs,
        endedAt: tsMs,
      });
    } else {
      const existingTurn = dbTurns[dbTurns.length - 1]!;
      if (turn.model) existingTurn.modelId = turn.model;
      existingTurn.inputTokens += turn.usage?.inputTokens ?? 0;
      existingTurn.outputTokens += turn.usage?.outputTokens ?? 0;
      existingTurn.endedAt = tsMs;
      if (turn.status === "error") existingTurn.status = "failed";
    }

    if (turn.model) {
      lastModelId = turn.model;
    }

    const blocks: RawPiDesktopBlock[] = [];
    if (turn.thinking && turn.thinking.trim()) {
      hasThinking = true;
      blocks.push({ type: "thinking", thinking: turn.thinking });
    }
    const cleanText = isSyntheticToolPlaceholder(turn.content, turn.toolCalls)
      ? ""
      : turn.content.trim();
    if (cleanText) {
      blocks.push({ type: "text", text: cleanText });
    }

    const emittedCalls: Array<{ id: string; call: ToolCall }> = [];
    for (const tc of turn.toolCalls ?? []) {
      const callId = tc.id && tc.id.trim() ? tc.id.trim() : `call_${randomUUID().slice(0, 8)}`;
      blocks.push({
        type: "toolCall",
        id: callId,
        name: tc.name,
        arguments: tc.arguments ?? {},
      });
      emittedCalls.push({ id: callId, call: tc });
    }

    if (blocks.length === 0) {
      blocks.push({ type: "text", text: turn.content });
    }

    seqCounter += 1;
    jsonlLines.push(
      JSON.stringify({
        type: "message",
        id: msgId,
        parentId: prevEntryId,
        sessionId,
        turnId: turnRowId,
        seq: seqCounter,
        timestamp: turn.createdAt,
        role: "assistant",
        text: cleanText || turn.content,
        ...(turn.model ? { modelId: turn.model } : {}),
        message: {
          role: "assistant",
          content: blocks,
          ...(turn.model ? { model: turn.model } : {}),
          ...(turn.usage
            ? {
                usage: {
                  input: turn.usage.inputTokens ?? 0,
                  output: turn.usage.outputTokens ?? 0,
                  cacheRead: turn.usage.cacheReadTokens ?? 0,
                  totalTokens:
                    turn.usage.totalTokens ??
                    (turn.usage.inputTokens ?? 0) + (turn.usage.outputTokens ?? 0),
                },
              }
            : {}),
          stopReason: turn.status === "error" ? "error" : "stop",
          timestamp: tsMs,
        },
      }),
    );
    prevEntryId = msgId;

    dbMessages.push({
      id: msgId,
      turnId: turnRowId,
      seq: seqCounter,
      role: "assistant",
      toolName: emittedCalls[0]?.call.name ?? null,
      isError: turn.status === "error" ? 1 : 0,
      text: cleanText || turn.content,
      createdAt: tsMs,
    });

    for (const { id: callId, call } of emittedCalls) {
      if (call.output === undefined && !call.error) continue;
      const resId = randomUUID();
      seqCounter += 1;
      const resText = call.error
        ? call.error
        : typeof call.output === "string"
          ? call.output
          : JSON.stringify(call.output);
      jsonlLines.push(
        JSON.stringify({
          type: "message",
          id: resId,
          parentId: prevEntryId,
          sessionId,
          turnId: turnRowId,
          seq: seqCounter,
          timestamp: turn.createdAt,
          role: "toolResult",
          text: resText,
          message: {
            role: "toolResult",
            toolCallId: callId,
            toolName: call.name,
            content: [{ type: "text", text: resText }],
            isError: Boolean(call.error),
            timestamp: tsMs,
          },
        }),
      );
      prevEntryId = resId;

      dbMessages.push({
        id: resId,
        turnId: turnRowId,
        seq: seqCounter,
        role: "tool",
        toolName: call.name,
        isError: call.error ? 1 : 0,
        text: resText,
        createdAt: tsMs,
      });
    }
  }

  // 1. Write `sessions/<sessionId>.jsonl` atomically
  mkdirSync(sessionsDir, { recursive: true });
  const tmpJsonl = `${jsonlPath}.huma-tmp-${process.pid}-${Date.now()}`;
  writeFileSync(tmpJsonl, `${jsonlLines.join("\n")}\n`, "utf-8");
  renameSync(tmpJsonl, jsonlPath);

  // 2. Upsert `pi.sqlite` index tables (`projects`, `sessions`, `turns`, `messages`)
  mkdirSync(dirname(dbPath), { recursive: true });
  const db = new Database(dbPath);
  try {
    db.exec("PRAGMA busy_timeout = 3000;");
    db.exec(`
      CREATE TABLE IF NOT EXISTS projects (
        id             INTEGER PRIMARY KEY,
        path           TEXT NOT NULL UNIQUE,
        name           TEXT NOT NULL,
        pinned         INTEGER NOT NULL DEFAULT 0,
        created_at     INTEGER NOT NULL,
        last_opened_at INTEGER NOT NULL
      );
      CREATE TABLE IF NOT EXISTS sessions (
        id              TEXT PRIMARY KEY,
        title           TEXT NOT NULL DEFAULT '',
        project_id      INTEGER REFERENCES projects(id) ON DELETE SET NULL,
        provider_id     TEXT,
        model_id        TEXT,
        mode            TEXT NOT NULL DEFAULT 'agent',
        thinking_level  TEXT NOT NULL DEFAULT 'off',
        permission_mode TEXT NOT NULL DEFAULT 'inherit',
        source          TEXT,
        pinned          INTEGER NOT NULL DEFAULT 0,
        last_seq        INTEGER NOT NULL DEFAULT 0,
        created_at      INTEGER NOT NULL,
        updated_at      INTEGER NOT NULL
      );
      CREATE TABLE IF NOT EXISTS turns (
        id            TEXT PRIMARY KEY,
        session_id    TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
        status        TEXT NOT NULL DEFAULT 'running',
        provider_id   TEXT,
        model_id      TEXT,
        error_code    TEXT,
        input_tokens  INTEGER NOT NULL DEFAULT 0,
        output_tokens INTEGER NOT NULL DEFAULT 0,
        usage_json    TEXT,
        started_at    INTEGER NOT NULL,
        ended_at      INTEGER
      );
      CREATE TABLE IF NOT EXISTS messages (
        mid          INTEGER PRIMARY KEY,
        id           TEXT NOT NULL UNIQUE,
        session_id   TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
        turn_id      TEXT REFERENCES turns(id) ON DELETE SET NULL,
        seq          INTEGER NOT NULL,
        role         TEXT NOT NULL,
        tool_name    TEXT,
        is_error     INTEGER NOT NULL DEFAULT 0,
        text         TEXT,
        created_at   INTEGER NOT NULL,
        UNIQUE (session_id, seq)
      );
    `);

    const tx = db.transaction(() => {
      const projName = basename(targetCwd) || targetCwd;
      db.query(
        `INSERT INTO projects (path, name, pinned, created_at, last_opened_at)
         VALUES (?, ?, 0, ?, ?)
         ON CONFLICT(path) DO UPDATE SET last_opened_at = excluded.last_opened_at`,
      ).run(targetCwd, projName, createdAtMs, updatedAtMs);

      const projRow = db
        .query<{ id: number }, [string]>("SELECT id FROM projects WHERE path = ?")
        .get(targetCwd);
      const projectId = projRow?.id ?? null;

      const sessionCols = new Set(
        db
          .query<{ name: string }, []>("PRAGMA table_info(sessions)")
          .all()
          .map((c) => c.name),
      );

      const sessionValues: Record<string, string | number | null> = {
        id: sessionId,
        title: snapshot.meta.title,
        project_id: projectId,
        model_id: lastModelId,
        mode: "agent",
        thinking_level: hasThinking ? "high" : "off",
        permission_mode: "inherit",
        source: "huma",
        pinned: 0,
        last_seq: seqCounter,
        created_at: createdAtMs,
        updated_at: updatedAtMs,
      };

      const cols = Object.keys(sessionValues).filter((c) => sessionCols.has(c));
      const placeholders = cols.map(() => "?").join(", ");
      const updates = cols
        .filter((c) => c !== "id")
        .map((c) => `${c} = excluded.${c}`)
        .join(", ");
      const paramsList = cols.map((c) => sessionValues[c] ?? null);

      db.query(
        `INSERT INTO sessions (${cols.join(", ")}) VALUES (${placeholders})
         ON CONFLICT(id) DO UPDATE SET ${updates}`,
      ).run(...paramsList);

      db.query("DELETE FROM messages WHERE session_id = ?").run(sessionId);
      db.query("DELETE FROM turns WHERE session_id = ?").run(sessionId);

      const insertTurn = db.query(
        `INSERT INTO turns (
          id, session_id, status, model_id, input_tokens, output_tokens, started_at, ended_at
        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?)`,
      );
      for (const tr of dbTurns) {
        insertTurn.run(
          tr.id,
          sessionId,
          tr.status,
          tr.modelId,
          tr.inputTokens,
          tr.outputTokens,
          tr.startedAt,
          tr.endedAt,
        );
      }

      const insertMsg = db.query(
        `INSERT INTO messages (
          id, session_id, turn_id, seq, role, tool_name, is_error, text, created_at
        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)`,
      );
      for (const mr of dbMessages) {
        insertMsg.run(
          mr.id,
          sessionId,
          mr.turnId,
          mr.seq,
          mr.role,
          mr.toolName,
          mr.isError,
          mr.text,
          mr.createdAt,
        );
      }
    });

    tx();
  } finally {
    db.close();
  }

  return { jsonlPath, backupPath };
}

export class PiDesktopAdapter implements HarnessAdapter {
  readonly id = "pi-desktop" as const;
  readonly displayName = "Pi Desktop";

  readonly piDesktopDir: string;
  readonly dbPath: string;
  readonly sessionsDir: string;

  constructor(options?: PiDesktopAdapterOptions) {
    const baseHome = options?.homeDir ?? homedir();
    this.piDesktopDir = options?.piDesktopDir ?? resolveDefaultPiDesktopDir(baseHome);
    this.dbPath = join(this.piDesktopDir, "pi.sqlite");
    this.sessionsDir = join(this.piDesktopDir, "sessions");
  }

  async detect(): Promise<HarnessDetectionResult> {
    if (existsSync(this.dbPath)) {
      return {
        harness: this.id,
        displayName: this.displayName,
        detected: true,
        dataDir: this.piDesktopDir,
      };
    }
    if (existsSync(this.sessionsDir)) {
      return {
        harness: this.id,
        displayName: this.displayName,
        detected: true,
        dataDir: this.sessionsDir,
      };
    }
    if (existsSync(this.piDesktopDir)) {
      return {
        harness: this.id,
        displayName: this.displayName,
        detected: true,
        dataDir: this.piDesktopDir,
      };
    }
    return {
      harness: this.id,
      displayName: this.displayName,
      detected: false,
      dataDir: null,
    };
  }

  private listJsonlFilesMap(): Map<string, string> {
    const map = new Map<string, string>();
    if (!existsSync(this.sessionsDir)) return map;
    for (const entry of readdirSync(this.sessionsDir, { withFileTypes: true })) {
      if (entry.isFile() && entry.name.endsWith(".jsonl")) {
        const id = basename(entry.name, ".jsonl");
        map.set(id, join(this.sessionsDir, entry.name));
      }
    }
    return map;
  }

  async listSessions(filter?: ListSessionsFilter): Promise<RawHarnessSessionSummary[]> {
    const dbSnap = readPiDesktopDatabase(this.piDesktopDir);
    const dbSessionMap = new Map<string, PiDesktopSessionRow>();
    for (const row of dbSnap.sessions) {
      dbSessionMap.set(row.id, row);
    }

    const jsonlMap = this.listJsonlFilesMap();
    const allIds = new Set<string>([...dbSessionMap.keys(), ...jsonlMap.keys()]);
    const summaries: RawHarnessSessionSummary[] = [];

    for (const sessionId of allIds) {
      const dbRow = dbSessionMap.get(sessionId);
      const jsonlPath = jsonlMap.get(sessionId);

      let turnsCount = 0;
      let firstUserText: string | null = null;
      let jsonlCwd: string | null = null;
      let jsonlTitle: string | null = null;
      let jsonlUpdatedIso: string | null = null;

      if (jsonlPath) {
        const parsed = parsePiDesktopJsonlFile(jsonlPath);
        turnsCount = parsed.turns.length;
        firstUserText = parsed.turns.find((t) => t.role === "user")?.content ?? null;
        jsonlCwd = parsed.cwd;
        jsonlTitle = parsed.explicitTitle;
        jsonlUpdatedIso = parsed.lastTimestamp ?? statSync(jsonlPath).mtime.toISOString();
      }

      if (turnsCount === 0) {
        const dbMessages = dbSnap.messagesBySession.get(sessionId) ?? [];
        const dbTurns = dbSnap.turnsBySession.get(sessionId) ?? [];
        const reconstructed = reconstructTurnsFromSqlite(
          dbMessages,
          dbTurns,
          dbRow?.modelId ?? null,
        );
        turnsCount = reconstructed.turns.length;
        if (!firstUserText) {
          firstUserText = reconstructed.turns.find((t) => t.role === "user")?.content ?? null;
        }
      }

      if (turnsCount === 0) {
        continue;
      }

      const projectPath = dbRow?.projectPath ?? jsonlCwd ?? null;
      if (filter?.projectPath && !pathsMatchProject(projectPath, filter.projectPath)) {
        continue;
      }

      const title = derivePiDesktopTitle(dbRow?.title || jsonlTitle, firstUserText, sessionId);
      const updatedAt = dbRow?.updatedAtIso ?? jsonlUpdatedIso ?? new Date().toISOString();

      summaries.push({
        harness: "pi-desktop",
        conversationId: sessionId,
        title,
        projectPath,
        workspacePaths: projectPath ? [projectPath] : [],
        updatedAt,
        stepCount: turnsCount,
        harnessProjectId: dbRow?.projectId !== null && dbRow?.projectId !== undefined
          ? String(dbRow.projectId)
          : null,
        hasTranscript: true,
      });
    }

    summaries.sort((a, b) => b.updatedAt.localeCompare(a.updatedAt));
    if (filter?.limit && filter.limit > 0) {
      return summaries.slice(0, filter.limit);
    }
    return summaries;
  }

  async exportSession(
    conversationId: string,
    options?: ExportSessionOptions,
  ): Promise<ExportedHarnessSession> {
    const dbSnap = readPiDesktopDatabase(this.piDesktopDir);
    const dbRow = dbSnap.sessions.find((s) => s.id === conversationId);
    const jsonlMap = this.listJsonlFilesMap();
    const jsonlPath = jsonlMap.get(conversationId);

    if (!dbRow && !jsonlPath) {
      throw new Error(
        `Pi Desktop session "${conversationId}" not found under ${this.piDesktopDir}.`,
      );
    }

    let turns: AppendTurnInput[] = [];
    const modelsSet = new Set<string>();
    let jsonlCwd: string | null = null;
    let jsonlTitle: string | null = null;
    let firstTimestamp: string | null = null;
    let lastTimestamp: string | null = null;

    if (jsonlPath) {
      const parsed = parsePiDesktopJsonlFile(jsonlPath, options);
      turns = parsed.turns;
      for (const m of parsed.modelsUsed) modelsSet.add(m);
      jsonlCwd = parsed.cwd;
      jsonlTitle = parsed.explicitTitle;
      firstTimestamp = parsed.firstTimestamp;
      lastTimestamp = parsed.lastTimestamp;
    }

    const dbTurns = dbSnap.turnsBySession.get(conversationId) ?? [];
    if (turns.length === 0) {
      const dbMessages = dbSnap.messagesBySession.get(conversationId) ?? [];
      const reconstructed = reconstructTurnsFromSqlite(
        dbMessages,
        dbTurns,
        dbRow?.modelId ?? null,
        options,
      );
      turns = reconstructed.turns;
      for (const m of reconstructed.modelsUsed) modelsSet.add(m);
    }

    if (dbRow?.modelId) {
      modelsSet.add(dbRow.modelId);
      for (const t of turns) {
        if (t.role === "assistant" && !t.model) {
          t.model = dbRow.modelId;
        }
      }
    }

    const projectPath = dbRow?.projectPath ?? jsonlCwd ?? null;
    const firstUserText = turns.find((t) => t.role === "user")?.content ?? null;
    const title = derivePiDesktopTitle(dbRow?.title || jsonlTitle, firstUserText, conversationId);
    const modelsUsed = Array.from(modelsSet).sort();

    const now = new Date().toISOString();
    const createdAt = firstTimestamp ?? dbRow?.createdAtIso ?? now;
    const updatedAt =
      dbRow?.updatedAtIso ??
      lastTimestamp ??
      (jsonlPath ? statSync(jsonlPath).mtime.toISOString() : now);

    return {
      meta: {
        title,
        sourceHarness: "pi-desktop",
        sourceConversationId: conversationId,
        codeCommitSha: null,
        codeBranch: null,
        tags: ["pi-desktop"],
        metadata: modelsUsed.length > 0 ? { modelsUsed } : undefined,
        createdAt,
        updatedAt,
      },
      projectPath,
      turns,
      artifacts: [],
      contextMarkdown: synthesizePiDesktopContext({
        title,
        sessionId: conversationId,
        projectPath,
        modelsUsed,
        turns,
      }),
    };
  }

  async restoreSession(
    snapshot: HistoricalSessionSnapshot,
    options: RestoreSessionOptions,
  ): Promise<RestoreSessionResult> {
    const handoffBundle = materializeHandoffBundle(options.paths, snapshot, {
      outDir: options.outDir,
      targetHarness: "pi-desktop",
    });

    const targetCwd = resolve(options.targetProjectPath ?? process.cwd());
    const requestedMode = options.mode ?? "auto";
    const launchCommand =
      process.platform === "darwin"
        ? `open -a "Pi Desktop" ${JSON.stringify(targetCwd)}`
        : `pi-desktop ${JSON.stringify(targetCwd)}`;

    if (requestedMode === "handoff" || options.dryRun) {
      return {
        harness: "pi-desktop",
        mode: "handoff",
        handoffBundle,
        launchCommand,
        instructions: `Materialized Pi Desktop handoff at ${handoffBundle.handoffPath}\nOpen workspace in Pi Desktop: ${launchCommand}`,
      };
    }

    const reuseId =
      snapshot.meta.sourceHarness === "pi-desktop" &&
      snapshot.meta.sourceConversationId &&
      UUID_REGEX.test(snapshot.meta.sourceConversationId);
    const sessionId = reuseId ? snapshot.meta.sourceConversationId! : randomUUID();

    const targetJsonl = join(this.sessionsDir, `${sessionId}.jsonl`);
    const existingDbSnap = readPiDesktopDatabase(this.piDesktopDir);
    const existsInDb = existingDbSnap.sessions.some((s) => s.id === sessionId);

    if ((existsSync(targetJsonl) || existsInDb) && !options.force) {
      throw new Error(
        `Pi Desktop session "${sessionId}" already exists under "${this.piDesktopDir}". Pass --force to overwrite it safely.`,
      );
    }

    const { jsonlPath, backupPath } = writePiDesktopNativeSession({
      piDesktopDir: this.piDesktopDir,
      sessionId,
      targetCwd,
      snapshot,
    });

    return {
      harness: "pi-desktop",
      mode: "native",
      conversationId: sessionId,
      nativePath: jsonlPath,
      backupPath,
      handoffBundle,
      launchCommand,
      instructions: [
        `Restored native Pi Desktop session (${snapshot.turns.length} turn(s)) into:`,
        `  Transcript: ${jsonlPath}`,
        `  SQLite DB:  ${this.dbPath}`,
        ...(backupPath ? [`  DB Backup:  ${backupPath}`] : []),
        `Open in Pi Desktop: ${launchCommand}`,
      ].join("\n"),
    };
  }
}

export function createPiDesktopAdapter(options?: PiDesktopAdapterOptions): PiDesktopAdapter {
  return new PiDesktopAdapter(options);
}
