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

export interface WorkBuddyAdapterOptions {
  homeDir?: string;
  workbuddyDir?: string;
}

export interface WorkBuddySessionDbRow {
  id: string;
  cwd: string | null;
  userId: string;
  title: string | null;
  customTitle: string | null;
  status: string;
  createdAtIso: string;
  updatedAtIso: string;
  isDeleted: boolean;
  mode: string | null;
  model: string | null;
  spaceId: string | null;
}

interface RawWorkBuddyContentBlock {
  type?: string;
  text?: string;
  thinking?: string;
}

interface RawWorkBuddyUsage {
  input_tokens?: number;
  output_tokens?: number;
  cache_read_input_tokens?: number;
  total_tokens?: number;
  inputTokens?: number;
  outputTokens?: number;
  cacheReadTokens?: number;
  totalTokens?: number;
}

interface RawWorkBuddyEntry {
  id?: string;
  parentId?: string | null;
  timestamp?: number | string;
  type?: string;
  role?: string;
  status?: string;
  sessionId?: string;
  cwd?: string;
  aiTitle?: string;
  callId?: string;
  name?: string;
  arguments?: unknown;
  output?: unknown;
  content?: string | RawWorkBuddyContentBlock[];
  rawContent?: string | RawWorkBuddyContentBlock[];
  providerData?: {
    model?: string;
    requestModelId?: string;
    agent?: string;
    error?: unknown;
    usage?: RawWorkBuddyUsage;
  };
  message?: {
    usage?: RawWorkBuddyUsage;
  };
  meta?: Record<string, unknown>;
}

export interface ParsedWorkBuddyTranscript {
  sessionId: string;
  filePath: string;
  cwd: string | null;
  aiTitle: string | null;
  turns: AppendTurnInput[];
  modelsUsed: string[];
  firstTimestamp: string | null;
  lastTimestamp: string | null;
}

const UUID_REGEX = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

/**
 * Encodes an absolute workspace path into WorkBuddy's `~/.workbuddy/projects/<encoded>/`
 * directory name (strips leading slashes and replaces `/`, `\`, `:` with `-`).
 */
export function encodeWorkBuddyProjectPath(absPath: string): string {
  return resolve(absPath).replace(/^[\\/]+/, "").replace(/[\\/:]/g, "-");
}

function resolveDefaultWorkBuddyDir(baseHome: string): string {
  const candidates = [
    join(baseHome, ".workbuddy"),
    join(baseHome, "Library", "Application Support", "WorkBuddy"),
    join(baseHome, ".config", "workbuddy"),
  ];
  for (const candidate of candidates) {
    if (existsSync(join(candidate, "workbuddy.db")) || existsSync(join(candidate, "projects"))) {
      return candidate;
    }
  }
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
        if (item && typeof item === "object") {
          if ("text" in item && typeof item.text === "string") return item.text;
          if ("thinking" in item && typeof item.thinking === "string") return item.thinking;
        }
        return "";
      })
      .filter((s) => s.trim().length > 0)
      .join("\n\n");
  }
  return "";
}

function formatToolResultText(output: unknown): string {
  if (typeof output === "string") return output;
  if (output === null || output === undefined) return "";
  if (typeof output === "object") {
    const rec = output as Record<string, unknown>;
    if (typeof rec.text === "string") return rec.text;
    if (typeof rec.content === "string") return rec.content;
    if (Array.isArray(rec.content)) {
      const extracted = extractTextFromBlocks(rec.content);
      if (extracted) return extracted;
    }
  }
  try {
    return JSON.stringify(output);
  } catch {
    return String(output);
  }
}

function parseWorkBuddyUsage(raw: RawWorkBuddyUsage | undefined): TokenUsage | undefined {
  if (!raw) return undefined;
  const inputTokens =
    typeof raw.input_tokens === "number"
      ? raw.input_tokens
      : typeof raw.inputTokens === "number"
        ? raw.inputTokens
        : undefined;
  const outputTokens =
    typeof raw.output_tokens === "number"
      ? raw.output_tokens
      : typeof raw.outputTokens === "number"
        ? raw.outputTokens
        : undefined;
  const cacheReadTokens =
    typeof raw.cache_read_input_tokens === "number"
      ? raw.cache_read_input_tokens
      : typeof raw.cacheReadTokens === "number"
        ? raw.cacheReadTokens
        : undefined;
  const totalTokens =
    typeof raw.total_tokens === "number"
      ? raw.total_tokens
      : typeof raw.totalTokens === "number"
        ? raw.totalTokens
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

function deriveWorkBuddyTitle(params: {
  customTitle?: string | null;
  dbTitle?: string | null;
  aiTitle?: string | null;
  firstUserText?: string | null;
  sessionId: string;
}): string {
  for (const candidate of [params.customTitle, params.dbTitle, params.aiTitle]) {
    if (candidate && candidate.trim().length > 0) {
      return candidate.trim();
    }
  }
  if (params.firstUserText) {
    const firstLine = params.firstUserText.split(/\r?\n/)[0]?.trim() ?? "";
    if (firstLine.length > 0) {
      return firstLine.length > 72 ? `${firstLine.slice(0, 71)}…` : firstLine;
    }
  }
  return `WorkBuddy Session ${params.sessionId.slice(0, 8)}`;
}

/**
 * Safely snapshots `~/.workbuddy/workbuddy.db` (+ WAL/SHM sidecars) into a temporary
 * directory and reads session rows without locking or mutating the live database.
 */
export function readWorkBuddySessionsDb(workbuddyDir: string): WorkBuddySessionDbRow[] {
  const dbPath = join(workbuddyDir, "workbuddy.db");
  if (!existsSync(dbPath)) {
    return [];
  }

  const snapshotDir = mkdtempSync(join(tmpdir(), "huma-workbuddy-db-"));
  try {
    const dstDb = join(snapshotDir, "workbuddy.db");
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
      const hasSessions = db
        .query<{ name: string }, []>(
          "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'sessions'",
        )
        .get();
      if (!hasSessions) {
        return [];
      }

      const colNames = new Set(
        db
          .query<{ name: string }, []>("PRAGMA table_info(sessions)")
          .all()
          .map((c) => c.name),
      );

      const selectExpr = (col: string, fallback = "NULL") =>
        colNames.has(col) ? col : `${fallback} AS ${col}`;

      const rows = db
        .query<
          {
            id: string;
            cwd: string | null;
            user_id: string | null;
            title: string | null;
            custom_title: string | null;
            status: string | null;
            created_at: number | string | null;
            updated_at: number | string | null;
            last_activity_at: number | string | null;
            deleted_at: number | null;
            mode: string | null;
            model: string | null;
            space_id: string | null;
          },
          []
        >(
          `SELECT
            id,
            ${selectExpr("cwd")},
            ${selectExpr("user_id", "'local'")},
            ${selectExpr("title")},
            ${selectExpr("custom_title")},
            ${selectExpr("status", "'completed'")},
            ${selectExpr("created_at")},
            ${selectExpr("updated_at")},
            ${selectExpr("last_activity_at")},
            ${selectExpr("deleted_at")},
            ${selectExpr("mode")},
            ${selectExpr("model")},
            ${selectExpr("space_id")}
          FROM sessions
          ORDER BY updated_at DESC`,
        )
        .all();

      const nowIso = new Date().toISOString();
      return rows.map((row) => {
        const deletedNum =
          row.deleted_at !== null && row.deleted_at !== undefined ? Number(row.deleted_at) : -1;
        const createdAtIso = normalizeTimestamp(row.created_at) ?? nowIso;
        const updatedAtIso =
          normalizeTimestamp(row.last_activity_at) ??
          normalizeTimestamp(row.updated_at) ??
          createdAtIso;
        return {
          id: row.id,
          cwd: row.cwd && row.cwd.trim() ? row.cwd.trim() : null,
          userId: row.user_id && row.user_id.trim() ? row.user_id.trim() : "local",
          title: row.title && row.title.trim() ? row.title.trim() : null,
          customTitle: row.custom_title && row.custom_title.trim() ? row.custom_title.trim() : null,
          status: row.status ?? "completed",
          createdAtIso,
          updatedAtIso,
          // In WorkBuddy SQLite, NULL or -1 indicates active; > 0 epoch ms indicates soft-deleted
          isDeleted: Number.isFinite(deletedNum) && deletedNum > 0,
          mode: row.mode ?? null,
          model: row.model && row.model.trim() ? row.model.trim() : null,
          spaceId: row.space_id ?? null,
        };
      });
    } finally {
      db.close();
    }
  } catch {
    return [];
  } finally {
    rmSync(snapshotDir, { recursive: true, force: true });
  }
}

export function parseWorkBuddySessionFile(
  filePath: string,
  options?: ExportSessionOptions,
): ParsedWorkBuddyTranscript {
  const rawText = readFileSync(filePath, "utf-8");
  const lines = rawText.split(/\r?\n/);

  let sessionId = basename(filePath, ".jsonl");
  let cwd: string | null = null;
  let aiTitle: string | null = null;
  let firstTimestamp: string | null = null;
  let lastTimestamp: string | null = null;

  const modelsSet = new Set<string>();
  const turns: AppendTurnInput[] = [];
  const toolCallsById = new Map<string, ToolCall>();
  const pendingThinkingParts: string[] = [];
  let seq = 0;

  const consumePendingThinking = (): string | null => {
    if (pendingThinkingParts.length === 0) return null;
    const joined = pendingThinkingParts.join("\n\n").trim();
    pendingThinkingParts.length = 0;
    return joined || null;
  };

  for (const line of lines) {
    const trimmed = line.trim();
    if (!trimmed) continue;

    let entry: RawWorkBuddyEntry;
    try {
      entry = JSON.parse(trimmed) as RawWorkBuddyEntry;
    } catch {
      continue;
    }

    if (typeof entry.sessionId === "string" && entry.sessionId.trim()) {
      sessionId = entry.sessionId.trim();
    }
    if (!cwd && typeof entry.cwd === "string" && entry.cwd.trim()) {
      cwd = entry.cwd.trim();
    }

    const ts = normalizeTimestamp(entry.timestamp);
    if (ts) {
      if (!firstTimestamp) firstTimestamp = ts;
      lastTimestamp = ts;
    }

    if (entry.type === "session-meta") {
      continue;
    }

    if (entry.type === "ai-title" && typeof entry.aiTitle === "string" && entry.aiTitle.trim()) {
      aiTitle = entry.aiTitle.trim();
      continue;
    }

    const entryModelRaw = entry.providerData?.model ?? entry.providerData?.requestModelId;
    const entryModel =
      typeof entryModelRaw === "string" && entryModelRaw.trim() ? entryModelRaw.trim() : null;
    if (entryModel) {
      modelsSet.add(entryModel);
    }

    if (entry.type === "reasoning") {
      const rawReasoning = extractTextFromBlocks(entry.rawContent).trim();
      const contentReasoning = extractTextFromBlocks(entry.content).trim();
      const reasoningText = rawReasoning || contentReasoning;
      if (reasoningText) {
        pendingThinkingParts.push(reasoningText);
      }
      continue;
    }

    if (entry.type === "function_call" && typeof entry.name === "string" && entry.name.trim()) {
      let parsedArgs: unknown = entry.arguments;
      if (typeof entry.arguments === "string") {
        try {
          parsedArgs = JSON.parse(entry.arguments);
        } catch {
          parsedArgs = entry.arguments;
        }
      }

      const callId =
        typeof entry.callId === "string" && entry.callId.trim()
          ? entry.callId.trim()
          : typeof entry.id === "string" && entry.id.trim()
            ? entry.id.trim()
            : undefined;

      const tc: ToolCall = {
        id: callId,
        name: entry.name.trim(),
        arguments: parsedArgs,
      };
      if (callId) {
        toolCallsById.set(callId, tc);
      }

      const thinking = consumePendingThinking();
      const usage = parseWorkBuddyUsage(entry.message?.usage ?? entry.providerData?.usage);

      seq += 1;
      turns.push({
        sequence: seq,
        role: "assistant",
        type: "tool_call",
        sourceHarness: "workbuddy",
        createdAt: ts ?? new Date().toISOString(),
        model: entryModel,
        content: `[Tool call: ${tc.name}]`,
        thinking,
        toolCalls: [tc],
        usage,
      });
      continue;
    }

    if (entry.type === "function_call_result") {
      const callId =
        typeof entry.callId === "string" && entry.callId.trim() ? entry.callId.trim() : null;
      const isErr = entry.status === "failed" || entry.status === "error";
      const outText = formatToolResultText(entry.output).trim();

      if (callId && toolCallsById.has(callId)) {
        const matched = toolCallsById.get(callId)!;
        if (isErr) {
          matched.error = outText || "Tool call failed";
        } else {
          matched.output = entry.output ?? outText;
        }
      }

      if (options?.includeToolResults && outText) {
        seq += 1;
        turns.push({
          sequence: seq,
          role: "tool",
          type: "tool_result",
          sourceHarness: "workbuddy",
          createdAt: ts ?? new Date().toISOString(),
          status: isErr ? "error" : "completed",
          content: outText,
        });
      }
      continue;
    }

    if (entry.type === "message") {
      const role = entry.role;
      if (role === "system") {
        if (options?.includeSystemMessages) {
          const sysText = extractTextFromBlocks(entry.content).trim();
          if (sysText) {
            seq += 1;
            turns.push({
              sequence: seq,
              role: "system",
              type: "message",
              sourceHarness: "workbuddy",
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

      const content = extractTextFromBlocks(entry.content).trim();
      const thinking = role === "assistant" ? consumePendingThinking() : null;
      if (!content && !thinking) {
        continue;
      }

      const usage =
        role === "assistant"
          ? parseWorkBuddyUsage(entry.message?.usage ?? entry.providerData?.usage)
          : undefined;

      let status: TurnStatus = "completed";
      if (entry.status === "failed" || entry.status === "error") {
        status = "error";
      } else if (entry.status === "cancelled" || entry.status === "canceled") {
        status = "cancelled";
      }

      seq += 1;
      turns.push({
        sequence: seq,
        role,
        type: "message",
        sourceHarness: "workbuddy",
        createdAt: ts ?? new Date().toISOString(),
        model: role === "assistant" ? entryModel : null,
        status,
        content: content || "[Thinking]",
        thinking,
        usage,
      });
    }
  }

  return {
    sessionId,
    filePath,
    cwd,
    aiTitle,
    turns,
    modelsUsed: Array.from(modelsSet).sort(),
    firstTimestamp,
    lastTimestamp,
  };
}

function synthesizeWorkBuddyContext(params: {
  title: string;
  sessionId: string;
  projectPath: string | null;
  modelsUsed: string[];
  turns: AppendTurnInput[];
}): string {
  const lines: string[] = [
    `# ${params.title}`,
    "",
    `- **Source Harness**: \`workbuddy\``,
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

function backupWorkBuddyDb(workbuddyDir: string, dbPath: string): string | undefined {
  if (!existsSync(dbPath)) return undefined;
  const backupsDir = join(workbuddyDir, ".huma-backups");
  mkdirSync(backupsDir, { recursive: true });
  const stamp = new Date().toISOString().replace(/[:.]/g, "-");
  const backupPath = join(backupsDir, `workbuddy.${stamp}.db`);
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

function writeWorkBuddyNativeSession(params: {
  workbuddyDir: string;
  targetFile: string;
  sessionId: string;
  targetCwd: string;
  snapshot: HistoricalSessionSnapshot;
}): { backupPath?: string } {
  const { workbuddyDir, targetFile, sessionId, targetCwd, snapshot } = params;
  const dbPath = join(workbuddyDir, "workbuddy.db");
  const backupPath = backupWorkBuddyDb(workbuddyDir, dbPath);

  const createdAtMs = toEpochMs(snapshot.meta.createdAt);
  const updatedAtMs = toEpochMs(snapshot.meta.updatedAt || snapshot.meta.createdAt);

  const lines: string[] = [];
  lines.push(
    JSON.stringify({
      type: "session-meta",
      id: randomUUID(),
      sessionId,
      timestamp: createdAtMs,
      meta: {
        "codebuddy.ai/hostKind": "workbuddy",
      },
    }),
  );

  if (snapshot.meta.title && snapshot.meta.title.trim()) {
    lines.push(
      JSON.stringify({
        timestamp: createdAtMs,
        type: "ai-title",
        aiTitle: snapshot.meta.title.trim(),
        sessionId,
        cwd: targetCwd,
      }),
    );
  }

  let prevId: string | null = null;
  let lastModel: string | null = null;

  for (const turn of snapshot.turns) {
    if (turn.role !== "user" && turn.role !== "assistant") {
      continue;
    }

    const tsMs = toEpochMs(turn.createdAt);

    if (turn.role === "user") {
      const userId = randomUUID();
      lines.push(
        JSON.stringify({
          id: userId,
          ...(prevId ? { parentId: prevId } : {}),
          timestamp: tsMs,
          type: "message",
          role: "user",
          content: [{ type: "input_text", text: turn.content }],
          providerData: { agent: "craft" },
          sessionId,
          cwd: targetCwd,
        }),
      );
      prevId = userId;
      continue;
    }

    if (turn.model && turn.model.trim()) {
      lastModel = turn.model.trim();
    }

    const usageObj = turn.usage
      ? {
          input_tokens: turn.usage.inputTokens ?? 0,
          output_tokens: turn.usage.outputTokens ?? 0,
          ...(turn.usage.cacheReadTokens !== undefined
            ? { cache_read_input_tokens: turn.usage.cacheReadTokens }
            : {}),
          total_tokens:
            turn.usage.totalTokens ??
            (turn.usage.inputTokens ?? 0) + (turn.usage.outputTokens ?? 0),
        }
      : undefined;

    if (turn.thinking && turn.thinking.trim()) {
      const reasoningId = randomUUID();
      lines.push(
        JSON.stringify({
          id: reasoningId,
          ...(prevId ? { parentId: prevId } : {}),
          timestamp: tsMs,
          type: "reasoning",
          providerData: {
            agent: "craft",
            ...(turn.model ? { model: turn.model } : {}),
          },
          content: [],
          rawContent: [{ type: "reasoning_text", text: turn.thinking }],
          sessionId,
          cwd: targetCwd,
        }),
      );
      prevId = reasoningId;
    }

    const hasToolCalls = Boolean(turn.toolCalls && turn.toolCalls.length > 0);
    const cleanText = isSyntheticToolPlaceholder(turn.content, turn.toolCalls)
      ? ""
      : turn.content.trim();

    if (hasToolCalls) {
      for (let i = 0; i < turn.toolCalls!.length; i += 1) {
        const tc = turn.toolCalls![i]!;
        const callEntryId = randomUUID();
        const callId = tc.id && tc.id.trim() ? tc.id.trim() : `call_${randomUUID().slice(0, 8)}`;
        const serializedArgs =
          typeof tc.arguments === "string" ? tc.arguments : JSON.stringify(tc.arguments ?? {});

        lines.push(
          JSON.stringify({
            id: callEntryId,
            ...(prevId ? { parentId: prevId } : {}),
            timestamp: tsMs,
            type: "function_call",
            providerData: {
              agent: "craft",
              ...(turn.model ? { model: turn.model } : {}),
            },
            callId,
            name: tc.name,
            arguments: serializedArgs,
            ...(i === 0 && !cleanText && usageObj ? { message: { usage: usageObj } } : {}),
            sessionId,
            cwd: targetCwd,
          }),
        );
        prevId = callEntryId;

        if (tc.output !== undefined || tc.error) {
          const resultEntryId = randomUUID();
          lines.push(
            JSON.stringify({
              id: resultEntryId,
              parentId: prevId,
              timestamp: tsMs,
              type: "function_call_result",
              name: tc.name,
              callId,
              status: tc.error ? "failed" : "completed",
              output: tc.error ?? tc.output,
              providerData: {
                agent: "craft",
                ...(turn.model ? { model: turn.model } : {}),
              },
              sessionId,
              cwd: targetCwd,
            }),
          );
          prevId = resultEntryId;
        }
      }
    }

    if (cleanText || (!hasToolCalls && !turn.thinking)) {
      const msgId = randomUUID();
      lines.push(
        JSON.stringify({
          id: msgId,
          ...(prevId ? { parentId: prevId } : {}),
          timestamp: tsMs,
          type: "message",
          role: "assistant",
          status: turn.status === "error" ? "failed" : "completed",
          content: [{ type: "output_text", text: cleanText || turn.content }],
          providerData: {
            agent: "craft",
            ...(turn.model ? { model: turn.model } : {}),
          },
          ...(usageObj ? { message: { usage: usageObj } } : {}),
          sessionId,
          cwd: targetCwd,
        }),
      );
      prevId = msgId;
    }
  }

  // 1. Atomically write `projects/<encoded-cwd>/<sessionId>.jsonl`
  mkdirSync(dirname(targetFile), { recursive: true });
  const tmpFile = `${targetFile}.huma-tmp-${process.pid}-${Date.now()}`;
  writeFileSync(tmpFile, `${lines.join("\n")}\n`, "utf-8");
  renameSync(tmpFile, targetFile);

  // 2. Upsert `workbuddy.db` (`sessions` and `workspaces` tables)
  mkdirSync(dirname(dbPath), { recursive: true });
  const db = new Database(dbPath);
  try {
    db.exec("PRAGMA busy_timeout = 3000;");
    db.exec(`
      CREATE TABLE IF NOT EXISTS sessions (
        id TEXT PRIMARY KEY,
        cwd TEXT NOT NULL,
        user_id TEXT NOT NULL,
        title TEXT,
        custom_title TEXT,
        status TEXT NOT NULL DEFAULT 'Completed',
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL,
        deleted_at INTEGER,
        is_playground INTEGER NOT NULL DEFAULT 0,
        source_mode TEXT,
        is_background_automation INTEGER,
        mode TEXT,
        model TEXT,
        last_activity_at INTEGER,
        transport TEXT NOT NULL DEFAULT 'local',
        unread INTEGER NOT NULL DEFAULT 0,
        space_id TEXT
      );
      CREATE TABLE IF NOT EXISTS workspaces (
        path TEXT PRIMARY KEY,
        last_opened_at INTEGER NOT NULL
      );
    `);

    const tx = db.transaction(() => {
      // Reuse active WorkBuddy user_id if present so the session appears under the signed-in account
      const activeUserRow = db
        .query<{ user_id: string }, []>(
          "SELECT user_id FROM sessions WHERE user_id IS NOT NULL AND user_id != '' ORDER BY updated_at DESC LIMIT 1",
        )
        .get();
      const resolvedUserId = activeUserRow?.user_id ?? "local";

      const existingCols = new Set(
        db
          .query<{ name: string }, []>("PRAGMA table_info(sessions)")
          .all()
          .map((c) => c.name),
      );

      const valuesByCol: Record<string, string | number | null> = {
        id: sessionId,
        cwd: targetCwd,
        user_id: resolvedUserId,
        title: snapshot.meta.title,
        status: "completed",
        created_at: createdAtMs,
        updated_at: updatedAtMs,
        deleted_at: null,
        is_playground: 0,
        source_mode: "craft",
        mode: "craft",
        model: lastModel,
        last_activity_at: updatedAtMs,
        transport: "local",
        unread: 0,
      };

      const cols = Object.keys(valuesByCol).filter((c) => existingCols.has(c));
      const placeholders = cols.map(() => "?").join(", ");
      const updates = cols
        .filter((c) => c !== "id")
        .map((c) => `${c} = excluded.${c}`)
        .join(", ");
      const paramsList = cols.map((c) => valuesByCol[c] ?? null);

      db.query(
        `INSERT INTO sessions (${cols.join(", ")}) VALUES (${placeholders})
         ON CONFLICT(id) DO UPDATE SET ${updates}`,
      ).run(...paramsList);

      const hasWorkspaces = db
        .query<{ name: string }, []>(
          "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'workspaces'",
        )
        .get();
      if (hasWorkspaces) {
        db.query(
          `INSERT INTO workspaces (path, last_opened_at) VALUES (?, ?)
           ON CONFLICT(path) DO UPDATE SET last_opened_at = excluded.last_opened_at`,
        ).run(targetCwd, updatedAtMs);
      }
    });

    tx();
  } finally {
    db.close();
  }

  return { backupPath };
}

export class WorkBuddyAdapter implements HarnessAdapter {
  readonly id = "workbuddy" as const;
  readonly displayName = "WorkBuddy";

  readonly workbuddyDir: string;
  readonly dbPath: string;
  readonly projectsDir: string;
  readonly sessionsDir: string;

  constructor(options?: WorkBuddyAdapterOptions) {
    const baseHome = options?.homeDir ?? homedir();
    this.workbuddyDir = options?.workbuddyDir ?? resolveDefaultWorkBuddyDir(baseHome);
    this.dbPath = join(this.workbuddyDir, "workbuddy.db");
    this.projectsDir = join(this.workbuddyDir, "projects");
    this.sessionsDir = join(this.workbuddyDir, "sessions");
  }

  async detect(): Promise<HarnessDetectionResult> {
    if (existsSync(this.projectsDir)) {
      return {
        harness: this.id,
        displayName: this.displayName,
        detected: true,
        dataDir: this.projectsDir,
      };
    }
    if (existsSync(this.dbPath)) {
      return {
        harness: this.id,
        displayName: this.displayName,
        detected: true,
        dataDir: this.workbuddyDir,
      };
    }
    if (existsSync(this.workbuddyDir)) {
      return {
        harness: this.id,
        displayName: this.displayName,
        detected: true,
        dataDir: this.workbuddyDir,
      };
    }
    return {
      harness: this.id,
      displayName: this.displayName,
      detected: false,
      dataDir: null,
    };
  }

  private findAllTranscriptFiles(): Map<string, string> {
    const map = new Map<string, string>();

    const scanRoot = (rootDir: string): void => {
      if (!existsSync(rootDir)) return;
      for (const entry of readdirSync(rootDir, { withFileTypes: true })) {
        const full = join(rootDir, entry.name);
        if (entry.isDirectory()) {
          if (entry.name === "tool-results") continue;
          for (const sub of readdirSync(full, { withFileTypes: true })) {
            if (
              sub.isFile() &&
              sub.name.endsWith(".jsonl") &&
              !sub.name.endsWith(".file-rollback.jsonl")
            ) {
              map.set(basename(sub.name, ".jsonl"), join(full, sub.name));
            }
          }
        } else if (
          entry.isFile() &&
          entry.name.endsWith(".jsonl") &&
          !entry.name.endsWith(".file-rollback.jsonl")
        ) {
          map.set(basename(entry.name, ".jsonl"), full);
        }
      }
    };

    scanRoot(this.projectsDir);
    scanRoot(this.sessionsDir);
    return map;
  }

  async listSessions(filter?: ListSessionsFilter): Promise<RawHarnessSessionSummary[]> {
    const dbRows = readWorkBuddySessionsDb(this.workbuddyDir);
    const dbMap = new Map<string, WorkBuddySessionDbRow>();
    for (const row of dbRows) {
      dbMap.set(row.id, row);
    }

    const fileMap = this.findAllTranscriptFiles();
    const summaries: RawHarnessSessionSummary[] = [];

    for (const [sessionId, filePath] of fileMap.entries()) {
      const dbRow = dbMap.get(sessionId);
      if (dbRow?.isDeleted) {
        continue;
      }

      const parsed = parseWorkBuddySessionFile(filePath);
      if (parsed.turns.length === 0) {
        continue;
      }

      const projectPath = dbRow?.cwd ?? parsed.cwd ?? null;
      if (filter?.projectPath && !pathsMatchProject(projectPath, filter.projectPath)) {
        continue;
      }

      const firstUserText = parsed.turns.find((t) => t.role === "user")?.content ?? null;
      const title = deriveWorkBuddyTitle({
        customTitle: dbRow?.customTitle,
        dbTitle: dbRow?.title,
        aiTitle: parsed.aiTitle,
        firstUserText,
        sessionId: parsed.sessionId,
      });

      const mtimeIso = statSync(filePath).mtime.toISOString();
      const updatedAt = dbRow?.updatedAtIso ?? parsed.lastTimestamp ?? mtimeIso;

      summaries.push({
        harness: "workbuddy",
        conversationId: parsed.sessionId,
        title,
        projectPath,
        workspacePaths: projectPath ? [projectPath] : [],
        updatedAt,
        stepCount: parsed.turns.length,
        status: dbRow?.status,
        harnessProjectId: dbRow?.spaceId && dbRow.spaceId !== "-1" ? dbRow.spaceId : null,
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
    const fileMap = this.findAllTranscriptFiles();
    let matchedFile = fileMap.get(conversationId) ?? null;

    if (!matchedFile) {
      for (const filePath of fileMap.values()) {
        const parsedCandidate = parseWorkBuddySessionFile(filePath, options);
        if (parsedCandidate.sessionId === conversationId) {
          matchedFile = filePath;
          break;
        }
      }
    }

    if (!matchedFile) {
      throw new Error(
        `WorkBuddy session "${conversationId}" not found under ${this.workbuddyDir}.`,
      );
    }

    const parsed = parseWorkBuddySessionFile(matchedFile, options);
    const dbRows = readWorkBuddySessionsDb(this.workbuddyDir);
    const dbRow = dbRows.find((r) => r.id === parsed.sessionId || r.id === conversationId);

    const modelsSet = new Set<string>(parsed.modelsUsed);
    if (dbRow?.model) {
      modelsSet.add(dbRow.model);
      for (const t of parsed.turns) {
        if (t.role === "assistant" && !t.model) {
          t.model = dbRow.model;
        }
      }
    }
    const modelsUsed = Array.from(modelsSet).sort();

    const projectPath = dbRow?.cwd ?? parsed.cwd ?? null;
    const firstUserText = parsed.turns.find((t) => t.role === "user")?.content ?? null;
    const title = deriveWorkBuddyTitle({
      customTitle: dbRow?.customTitle,
      dbTitle: dbRow?.title,
      aiTitle: parsed.aiTitle,
      firstUserText,
      sessionId: parsed.sessionId,
    });

    const now = new Date().toISOString();
    const createdAt = parsed.firstTimestamp ?? dbRow?.createdAtIso ?? now;
    const updatedAt =
      dbRow?.updatedAtIso ?? parsed.lastTimestamp ?? statSync(matchedFile).mtime.toISOString();

    const metadata: Record<string, unknown> = {};
    if (modelsUsed.length > 0) {
      metadata.modelsUsed = modelsUsed;
    }
    if (dbRow?.mode) {
      metadata.workbuddyMode = dbRow.mode;
    }

    return {
      meta: {
        title,
        sourceHarness: "workbuddy",
        sourceConversationId: parsed.sessionId,
        codeCommitSha: null,
        codeBranch: null,
        tags: ["workbuddy"],
        metadata: Object.keys(metadata).length > 0 ? metadata : undefined,
        createdAt,
        updatedAt,
      },
      projectPath,
      turns: parsed.turns,
      artifacts: [],
      contextMarkdown: synthesizeWorkBuddyContext({
        title,
        sessionId: parsed.sessionId,
        projectPath,
        modelsUsed,
        turns: parsed.turns,
      }),
    };
  }

  async restoreSession(
    snapshot: HistoricalSessionSnapshot,
    options: RestoreSessionOptions,
  ): Promise<RestoreSessionResult> {
    const handoffBundle = materializeHandoffBundle(options.paths, snapshot, {
      outDir: options.outDir,
      targetHarness: "workbuddy",
    });

    const targetCwd = resolve(options.targetProjectPath ?? process.cwd());
    const requestedMode = options.mode ?? "auto";
    const launchCommand =
      process.platform === "darwin"
        ? `open -a "WorkBuddy" ${JSON.stringify(targetCwd)}`
        : `workbuddy ${JSON.stringify(targetCwd)}`;

    if (requestedMode === "handoff" || options.dryRun) {
      return {
        harness: "workbuddy",
        mode: "handoff",
        handoffBundle,
        launchCommand,
        instructions: `Materialized WorkBuddy handoff at ${handoffBundle.handoffPath}\nOpen workspace in WorkBuddy: ${launchCommand}`,
      };
    }

    const reuseId =
      snapshot.meta.sourceHarness === "workbuddy" &&
      snapshot.meta.sourceConversationId &&
      UUID_REGEX.test(snapshot.meta.sourceConversationId);
    const sessionId = reuseId ? snapshot.meta.sourceConversationId! : randomUUID();

    const encodedDir = join(this.projectsDir, encodeWorkBuddyProjectPath(targetCwd));
    const targetFile = join(encodedDir, `${sessionId}.jsonl`);

    if (existsSync(targetFile) && !options.force) {
      throw new Error(
        `WorkBuddy session file already exists at "${targetFile}". Pass --force to overwrite it safely.`,
      );
    }

    const { backupPath } = writeWorkBuddyNativeSession({
      workbuddyDir: this.workbuddyDir,
      targetFile,
      sessionId,
      targetCwd,
      snapshot,
    });

    return {
      harness: "workbuddy",
      mode: "native",
      conversationId: sessionId,
      nativePath: targetFile,
      backupPath,
      handoffBundle,
      launchCommand,
      instructions: [
        `Restored native WorkBuddy session (${snapshot.turns.length} turn(s)) into:`,
        `  Transcript: ${targetFile}`,
        `  SQLite DB:  ${this.dbPath}`,
        ...(backupPath ? [`  DB Backup:  ${backupPath}`] : []),
        `Open workspace in WorkBuddy: ${launchCommand}`,
      ].join("\n"),
    };
  }
}

export function createWorkBuddyAdapter(options?: WorkBuddyAdapterOptions): WorkBuddyAdapter {
  return new WorkBuddyAdapter(options);
}
