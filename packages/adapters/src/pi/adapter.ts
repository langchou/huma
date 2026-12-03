import { randomUUID } from "node:crypto";
import {
  existsSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  realpathSync,
  renameSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { homedir } from "node:os";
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

export interface PiAdapterOptions {
  homeDir?: string;
  piDir?: string;
  agentDir?: string;
}

interface RawPiContentBlock {
  type?: string;
  text?: string;
  thinking?: string;
  thinkingSignature?: string;
  id?: string;
  name?: string;
  arguments?: unknown;
  input?: unknown;
}

interface RawPiUsage {
  input?: number;
  output?: number;
  cacheRead?: number;
  cacheWrite?: number;
  totalTokens?: number;
  input_tokens?: number;
  output_tokens?: number;
  cache_read_input_tokens?: number;
}

interface RawPiMessage {
  role?: string;
  content?: string | RawPiContentBlock[];
  provider?: string;
  model?: string;
  api?: string;
  stopReason?: string;
  usage?: RawPiUsage;
  toolCallId?: string;
  toolName?: string;
  isError?: boolean;
  timestamp?: number | string;
}

interface RawPiEntry {
  type?: string;
  version?: number;
  id?: string;
  parentId?: string | null;
  timestamp?: string | number;
  cwd?: string;
  parentSession?: string;
  name?: string;
  provider?: string;
  modelId?: string;
  thinkingLevel?: string;
  summary?: string;
  customType?: string;
  content?: unknown;
  message?: RawPiMessage;
}

export interface ParsedPiSession {
  sessionId: string;
  filePath: string;
  cwd: string | null;
  parentSession: string | null;
  title: string;
  turns: AppendTurnInput[];
  modelsUsed: string[];
  firstTimestamp: string | null;
  lastTimestamp: string | null;
}

const UUID_REGEX = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

/**
 * Encodes an absolute working directory into Pi Coding Agent's
 * `~/.pi/agent/sessions/--<encoded-cwd>--/` directory name.
 * Strips leading slashes and replaces path separators (`/`, `\`, `:`) with `-`.
 */
export function encodePiProjectPath(absPath: string): string {
  const cleaned = resolve(absPath).replace(/^[\\/]+/, "").replace(/[\\/:]/g, "-");
  return `--${cleaned}--`;
}

/**
 * Formats an ISO-8601 timestamp into Pi's `<timestamp>_<uuid>.jsonl` filename prefix
 * (e.g. `2026-11-23T03-29-50-268Z`).
 */
export function formatPiTimestampForFilename(iso: string): string {
  const d = new Date(iso);
  const validIso = Number.isNaN(d.getTime()) ? new Date().toISOString() : d.toISOString();
  return validIso.replace(/[:.]/g, "-");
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
    const d = new Date(raw.trim());
    return Number.isNaN(d.getTime()) ? null : d.toISOString();
  }
  return null;
}

function extractIdFromPiFilename(filePath: string): string {
  const base = basename(filePath, ".jsonl");
  const uuidMatch = /([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})$/i.exec(base);
  if (uuidMatch?.[1]) return uuidMatch[1];
  const underscoreIdx = base.indexOf("_");
  if (underscoreIdx >= 0 && underscoreIdx + 1 < base.length) {
    return base.slice(underscoreIdx + 1);
  }
  return base;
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

function derivePiTitle(
  explicitName: string | null,
  firstUserText: string | null,
  sessionId: string,
): string {
  if (explicitName && explicitName.trim().length > 0) {
    return explicitName.trim();
  }
  if (firstUserText) {
    const firstLine = firstUserText.split(/\r?\n/)[0]?.trim() ?? "";
    if (firstLine.length > 0) {
      return firstLine.length > 72 ? `${firstLine.slice(0, 71)}…` : firstLine;
    }
  }
  return `Pi Session ${sessionId.slice(0, 8)}`;
}

/**
 * Resolves the active branch of entries in a Pi v2/v3 tree-structured JSONL transcript
 * by walking `parentId` pointers from the latest leaf node back to the root.
 * Falls back to file order for v1 linear transcripts without `id` links.
 */
function resolveActivePiBranch(nodes: RawPiEntry[], sessionHeaderId: string | null): RawPiEntry[] {
  if (nodes.length === 0) return [];

  const byId = new Map<string, RawPiEntry>();
  let lastWithId: RawPiEntry | null = null;
  for (const node of nodes) {
    if (typeof node.id === "string" && node.id.length > 0) {
      byId.set(node.id, node);
      lastWithId = node;
    }
  }

  if (!lastWithId || byId.size === 0) {
    return nodes;
  }

  const chain: RawPiEntry[] = [];
  const visited = new Set<string>();
  let curr: RawPiEntry | undefined = lastWithId;

  while (curr && typeof curr.id === "string" && !visited.has(curr.id)) {
    visited.add(curr.id);
    chain.push(curr);
    const parentId = curr.parentId;
    if (parentId === null || parentId === undefined || parentId === sessionHeaderId) {
      break;
    }
    curr = byId.get(parentId);
  }

  chain.reverse();
  const rootParent = chain[0]?.parentId;
  const reachedRoot =
    rootParent === null || rootParent === undefined || rootParent === sessionHeaderId;
  return reachedRoot ? chain : nodes;
}

function formatModelLabel(provider?: string, model?: string): string | null {
  const m = typeof model === "string" ? model.trim() : "";
  const p = typeof provider === "string" ? provider.trim() : "";
  if (!m) return null;
  if (p && !m.includes("/")) {
    return `${p}/${m}`;
  }
  return m;
}

function splitModelLabel(model: string | null | undefined): { provider?: string; model?: string } {
  if (!model || !model.trim()) return {};
  const trimmed = model.trim();
  const slashIdx = trimmed.indexOf("/");
  if (slashIdx > 0 && slashIdx + 1 < trimmed.length) {
    return {
      provider: trimmed.slice(0, slashIdx),
      model: trimmed.slice(slashIdx + 1),
    };
  }
  return { model: trimmed };
}

function mapStopReasonToStatus(stopReason: string | undefined): TurnStatus {
  if (!stopReason) return "completed";
  const lower = stopReason.toLowerCase();
  if (lower === "error") return "error";
  if (lower === "aborted" || lower === "cancelled" || lower === "canceled") return "cancelled";
  return "completed";
}

function parsePiUsage(raw: RawPiUsage | undefined): TokenUsage | undefined {
  if (!raw) return undefined;
  const inputTokens =
    typeof raw.input === "number"
      ? raw.input
      : typeof raw.input_tokens === "number"
        ? raw.input_tokens
        : undefined;
  const outputTokens =
    typeof raw.output === "number"
      ? raw.output
      : typeof raw.output_tokens === "number"
        ? raw.output_tokens
        : undefined;
  const cacheReadTokens =
    typeof raw.cacheRead === "number"
      ? raw.cacheRead
      : typeof raw.cache_read_input_tokens === "number"
        ? raw.cache_read_input_tokens
        : undefined;
  const totalTokens =
    typeof raw.totalTokens === "number"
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

export function parsePiSessionFile(
  filePath: string,
  options?: ExportSessionOptions,
): ParsedPiSession {
  const rawText = readFileSync(filePath, "utf-8");
  const lines = rawText.split(/\r?\n/);

  let sessionId = extractIdFromPiFilename(filePath);
  let sessionHeaderId: string | null = null;
  let cwd: string | null = null;
  let parentSession: string | null = null;
  let explicitName: string | null = null;
  let firstTimestamp: string | null = null;
  let lastTimestamp: string | null = null;

  const treeNodes: RawPiEntry[] = [];

  for (const line of lines) {
    const trimmed = line.trim();
    if (!trimmed) continue;

    let entry: RawPiEntry;
    try {
      entry = JSON.parse(trimmed) as RawPiEntry;
    } catch {
      continue;
    }

    const ts = normalizeTimestamp(entry.timestamp ?? entry.message?.timestamp);
    if (ts) {
      if (!firstTimestamp) firstTimestamp = ts;
      lastTimestamp = ts;
    }

    if (entry.type === "session") {
      if (typeof entry.id === "string" && entry.id.trim()) {
        sessionId = entry.id.trim();
        sessionHeaderId = sessionId;
      }
      if (typeof entry.cwd === "string" && entry.cwd.trim()) {
        cwd = entry.cwd.trim();
      }
      if (typeof entry.parentSession === "string" && entry.parentSession.trim()) {
        parentSession = entry.parentSession.trim();
      }
      continue;
    }

    if (entry.type === "session_info" && typeof entry.name === "string" && entry.name.trim()) {
      explicitName = entry.name.trim();
    }

    treeNodes.push(entry);
  }

  const activeBranch = resolveActivePiBranch(treeNodes, sessionHeaderId);
  const modelsSet = new Set<string>();
  const turns: AppendTurnInput[] = [];
  const toolCallsById = new Map<string, ToolCall>();

  let activeModel: string | null = null;
  let firstUserText: string | null = null;
  let seq = 0;

  for (const entry of activeBranch) {
    const ts = normalizeTimestamp(entry.timestamp ?? entry.message?.timestamp);

    if (entry.type === "session_info" && typeof entry.name === "string" && entry.name.trim()) {
      explicitName = entry.name.trim();
      continue;
    }

    if (entry.type === "model_change") {
      const nextModel = formatModelLabel(entry.provider, entry.modelId);
      if (nextModel) {
        activeModel = nextModel;
        modelsSet.add(nextModel);
      }
      continue;
    }

    if (entry.type === "compaction" || entry.type === "branch_summary") {
      if (options?.includeSystemMessages && typeof entry.summary === "string" && entry.summary.trim()) {
        seq += 1;
        turns.push({
          sequence: seq,
          role: "system",
          type: entry.type === "compaction" ? "checkpoint" : "system_event",
          sourceHarness: "pi",
          createdAt: ts ?? new Date().toISOString(),
          content: entry.summary.trim(),
        });
      }
      continue;
    }

    if (entry.type === "custom_message") {
      if (options?.includeSystemMessages) {
        const text = extractTextFromBlocks(entry.content).trim();
        if (text) {
          seq += 1;
          turns.push({
            sequence: seq,
            role: "system",
            type: "system_event",
            sourceHarness: "pi",
            createdAt: ts ?? new Date().toISOString(),
            content: text,
          });
        }
      }
      continue;
    }

    if (entry.type !== "message" || !entry.message) {
      continue;
    }

    const msg = entry.message;
    const role = msg.role;

    if (role === "system") {
      if (options?.includeSystemMessages) {
        const sysText = extractTextFromBlocks(msg.content).trim();
        if (sysText) {
          seq += 1;
          turns.push({
            sequence: seq,
            role: "system",
            type: "message",
            sourceHarness: "pi",
            createdAt: ts ?? new Date().toISOString(),
            content: sysText,
          });
        }
      }
      continue;
    }

    if (role === "toolResult") {
      const outText = extractTextFromBlocks(msg.content).trim();
      if (typeof msg.toolCallId === "string" && toolCallsById.has(msg.toolCallId)) {
        const matchedCall = toolCallsById.get(msg.toolCallId)!;
        if (msg.isError) {
          matchedCall.error = outText || "Tool execution error";
        } else if (outText) {
          matchedCall.output = outText;
        }
      }
      if (options?.includeToolResults && outText) {
        seq += 1;
        turns.push({
          sequence: seq,
          role: "tool",
          type: "tool_result",
          sourceHarness: "pi",
          createdAt: ts ?? new Date().toISOString(),
          status: msg.isError ? "error" : "completed",
          content: outText,
        });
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
      if (msg.content.trim().length > 0) {
        textParts.push(msg.content.trim());
      }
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
          if (tc.id) {
            toolCallsById.set(tc.id, tc);
          }
        }
      }
    }

    const content = textParts.join("\n\n").trim();
    const thinking = thinkingParts.length > 0 ? thinkingParts.join("\n\n") : null;
    if (!content && !thinking && toolCalls.length === 0) {
      continue;
    }

    if (role === "user" && !firstUserText && content.length > 0) {
      firstUserText = content;
    }

    const resolvedModel =
      role === "assistant" ? (formatModelLabel(msg.provider, msg.model) ?? activeModel) : null;
    if (resolvedModel) {
      modelsSet.add(resolvedModel);
    }

    const usage = role === "assistant" ? parsePiUsage(msg.usage) : undefined;
    const isToolOnly = !content && toolCalls.length > 0;

    seq += 1;
    turns.push({
      sequence: seq,
      role,
      type: isToolOnly ? "tool_call" : "message",
      sourceHarness: "pi",
      createdAt: ts ?? new Date().toISOString(),
      model: resolvedModel,
      status: role === "assistant" ? mapStopReasonToStatus(msg.stopReason) : "completed",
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

  return {
    sessionId,
    filePath,
    cwd,
    parentSession,
    title: derivePiTitle(explicitName, firstUserText, sessionId),
    turns,
    modelsUsed: Array.from(modelsSet).sort(),
    firstTimestamp,
    lastTimestamp,
  };
}

function synthesizePiContext(parsed: ParsedPiSession): string {
  const lines: string[] = [
    `# ${parsed.title}`,
    "",
    `- **Source Harness**: \`pi\``,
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

function shortTreeId(): string {
  return randomUUID().replace(/-/g, "").slice(0, 8);
}

function isSyntheticToolPlaceholder(content: string, toolCalls: ToolCall[] | undefined): boolean {
  if (!toolCalls || toolCalls.length === 0) return false;
  return /^\[Tool calls?:\s*.*\]$/.test(content.trim()) || content.trim() === "[Thinking]";
}

export function writePiNativeJsonl(
  targetFile: string,
  sessionId: string,
  targetCwd: string,
  snapshot: HistoricalSessionSnapshot,
): void {
  const createdAt = snapshot.meta.createdAt || new Date().toISOString();
  const lines: string[] = [];

  lines.push(
    JSON.stringify({
      type: "session",
      version: 3,
      id: sessionId,
      timestamp: createdAt,
      cwd: targetCwd,
    }),
  );

  let prevId: string | null = null;

  if (snapshot.meta.title && snapshot.meta.title.trim()) {
    const infoId = shortTreeId();
    lines.push(
      JSON.stringify({
        type: "session_info",
        id: infoId,
        parentId: prevId,
        timestamp: createdAt,
        name: snapshot.meta.title.trim(),
      }),
    );
    prevId = infoId;
  }

  for (const turn of snapshot.turns) {
    if (turn.role !== "user" && turn.role !== "assistant") {
      continue;
    }

    const turnTsMs = Date.parse(turn.createdAt) || Date.now();
    const entryId = shortTreeId();

    if (turn.role === "user") {
      lines.push(
        JSON.stringify({
          type: "message",
          id: entryId,
          parentId: prevId,
          timestamp: turn.createdAt,
          message: {
            role: "user",
            content: [{ type: "text", text: turn.content }],
            timestamp: turnTsMs,
          },
        }),
      );
      prevId = entryId;
      continue;
    }

    const blocks: RawPiContentBlock[] = [];
    if (turn.thinking && turn.thinking.trim()) {
      blocks.push({ type: "thinking", thinking: turn.thinking });
    }
    if (turn.content.trim().length > 0 && !isSyntheticToolPlaceholder(turn.content, turn.toolCalls)) {
      blocks.push({ type: "text", text: turn.content });
    }

    const emittedCalls: Array<{ id: string; call: ToolCall }> = [];
    for (const tc of turn.toolCalls ?? []) {
      const callId = tc.id && tc.id.trim() ? tc.id.trim() : `call_${shortTreeId()}`;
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

    const { provider, model } = splitModelLabel(turn.model);
    const usagePayload = turn.usage
      ? {
          input: turn.usage.inputTokens ?? 0,
          output: turn.usage.outputTokens ?? 0,
          cacheRead: turn.usage.cacheReadTokens ?? 0,
          cacheWrite: 0,
          totalTokens:
            turn.usage.totalTokens ??
            (turn.usage.inputTokens ?? 0) + (turn.usage.outputTokens ?? 0),
        }
      : undefined;

    lines.push(
      JSON.stringify({
        type: "message",
        id: entryId,
        parentId: prevId,
        timestamp: turn.createdAt,
        message: {
          role: "assistant",
          content: blocks,
          ...(provider ? { provider } : {}),
          ...(model ? { model } : {}),
          ...(usagePayload ? { usage: usagePayload } : {}),
          stopReason: turn.status === "error" ? "error" : turn.status === "cancelled" ? "aborted" : "stop",
          timestamp: turnTsMs,
        },
      }),
    );
    prevId = entryId;

    for (const { id: callId, call } of emittedCalls) {
      if (call.output === undefined && !call.error) continue;
      const resultId = shortTreeId();
      const resultText = call.error
        ? call.error
        : typeof call.output === "string"
          ? call.output
          : JSON.stringify(call.output);
      lines.push(
        JSON.stringify({
          type: "message",
          id: resultId,
          parentId: prevId,
          timestamp: turn.createdAt,
          message: {
            role: "toolResult",
            toolCallId: callId,
            toolName: call.name,
            content: [{ type: "text", text: resultText }],
            isError: Boolean(call.error),
            timestamp: turnTsMs,
          },
        }),
      );
      prevId = resultId;
    }
  }

  mkdirSync(dirname(targetFile), { recursive: true });
  const tmpPath = `${targetFile}.huma-tmp-${process.pid}-${Date.now()}`;
  writeFileSync(tmpPath, `${lines.join("\n")}\n`, "utf-8");
  renameSync(tmpPath, targetFile);
}

export class PiAdapter implements HarnessAdapter {
  readonly id = "pi" as const;
  readonly displayName = "Pi Coding Agent";

  readonly piDir: string;
  readonly agentDir: string;
  readonly sessionsDir: string;

  constructor(options?: PiAdapterOptions) {
    const baseHome = options?.homeDir ?? homedir();
    this.piDir = options?.piDir ?? join(baseHome, ".pi");
    this.agentDir = options?.agentDir ?? join(this.piDir, "agent");
    this.sessionsDir = join(this.agentDir, "sessions");
  }

  async detect(): Promise<HarnessDetectionResult> {
    if (existsSync(this.sessionsDir)) {
      return {
        harness: this.id,
        displayName: this.displayName,
        detected: true,
        dataDir: this.sessionsDir,
      };
    }
    if (existsSync(this.agentDir)) {
      return {
        harness: this.id,
        displayName: this.displayName,
        detected: true,
        dataDir: this.agentDir,
      };
    }
    if (existsSync(this.piDir)) {
      return {
        harness: this.id,
        displayName: this.displayName,
        detected: true,
        dataDir: this.piDir,
      };
    }
    return {
      harness: this.id,
      displayName: this.displayName,
      detected: false,
      dataDir: null,
    };
  }

  private findAllSessionFiles(): string[] {
    if (!existsSync(this.sessionsDir)) return [];
    const files: string[] = [];

    const walk = (dir: string): void => {
      for (const entry of readdirSync(dir, { withFileTypes: true })) {
        const full = join(dir, entry.name);
        if (entry.isDirectory()) {
          walk(full);
        } else if (entry.isFile() && entry.name.endsWith(".jsonl")) {
          files.push(full);
        }
      }
    };

    walk(this.sessionsDir);
    return files;
  }

  async listSessions(filter?: ListSessionsFilter): Promise<RawHarnessSessionSummary[]> {
    const files = this.findAllSessionFiles();
    const summaries: RawHarnessSessionSummary[] = [];

    for (const filePath of files) {
      const parsed = parsePiSessionFile(filePath);
      if (parsed.turns.length === 0) {
        continue;
      }
      if (filter?.projectPath && !pathsMatchProject(parsed.cwd, filter.projectPath)) {
        continue;
      }

      const mtimeIso = statSync(filePath).mtime.toISOString();
      summaries.push({
        harness: "pi",
        conversationId: parsed.sessionId,
        title: parsed.title,
        projectPath: parsed.cwd,
        workspacePaths: parsed.cwd ? [parsed.cwd] : [],
        updatedAt: parsed.lastTimestamp ?? mtimeIso,
        stepCount: parsed.turns.length,
        parentConversationId: parsed.parentSession,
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
    const files = this.findAllSessionFiles();
    let matched: ParsedPiSession | null = null;
    for (const filePath of files) {
      const parsed = parsePiSessionFile(filePath, options);
      if (
        parsed.sessionId === conversationId ||
        extractIdFromPiFilename(filePath) === conversationId ||
        basename(filePath, ".jsonl") === conversationId
      ) {
        matched = parsed;
        break;
      }
    }

    if (!matched) {
      throw new Error(`Pi session "${conversationId}" not found under ${this.sessionsDir}.`);
    }

    const now = new Date().toISOString();
    return {
      meta: {
        title: matched.title,
        sourceHarness: "pi",
        sourceConversationId: matched.sessionId,
        codeCommitSha: null,
        codeBranch: null,
        tags: ["pi"],
        metadata: matched.modelsUsed.length > 0 ? { modelsUsed: matched.modelsUsed } : undefined,
        createdAt: matched.firstTimestamp ?? now,
        updatedAt: matched.lastTimestamp ?? statSync(matched.filePath).mtime.toISOString(),
      },
      projectPath: matched.cwd,
      turns: matched.turns,
      artifacts: [],
      contextMarkdown: synthesizePiContext(matched),
    };
  }

  async restoreSession(
    snapshot: HistoricalSessionSnapshot,
    options: RestoreSessionOptions,
  ): Promise<RestoreSessionResult> {
    const handoffBundle = materializeHandoffBundle(options.paths, snapshot, {
      outDir: options.outDir,
      targetHarness: "pi",
    });

    const targetCwd = resolve(options.targetProjectPath ?? process.cwd());
    const requestedMode = options.mode ?? "auto";

    if (requestedMode === "handoff" || options.dryRun) {
      const launchCommand = `cd ${JSON.stringify(targetCwd)} && pi ${JSON.stringify(`Read ${handoffBundle.handoffPath} and continue the restored session.`)}`;
      return {
        harness: "pi",
        mode: "handoff",
        handoffBundle,
        launchCommand,
        instructions: `Materialized Pi handoff at ${handoffBundle.handoffPath}\nContinue with: ${launchCommand}`,
      };
    }

    const reuseId =
      snapshot.meta.sourceHarness === "pi" &&
      snapshot.meta.sourceConversationId &&
      UUID_REGEX.test(snapshot.meta.sourceConversationId);
    const sessionId = reuseId ? snapshot.meta.sourceConversationId! : randomUUID();

    const encodedDir = join(this.sessionsDir, encodePiProjectPath(targetCwd));
    const existingInTargetDir = existsSync(encodedDir)
      ? readdirSync(encodedDir)
          .filter((name) => name.endsWith(`_${sessionId}.jsonl`) || name === `${sessionId}.jsonl`)
          .map((name) => join(encodedDir, name))[0]
      : undefined;

    if (existingInTargetDir && !options.force) {
      throw new Error(
        `Pi session file already exists at "${existingInTargetDir}". Pass --force to overwrite it safely.`,
      );
    }

    const createdAt = snapshot.meta.createdAt || new Date().toISOString();
    const targetFile =
      existingInTargetDir ??
      join(encodedDir, `${formatPiTimestampForFilename(createdAt)}_${sessionId}.jsonl`);

    writePiNativeJsonl(targetFile, sessionId, targetCwd, snapshot);

    const launchCommand = `cd ${JSON.stringify(targetCwd)} && pi --session ${JSON.stringify(targetFile)}`;
    return {
      harness: "pi",
      mode: "native",
      conversationId: sessionId,
      nativePath: targetFile,
      handoffBundle,
      launchCommand,
      instructions: [
        `Wrote native Pi Coding Agent tree transcript (${snapshot.turns.length} turn(s)) to: ${targetFile}`,
        `Resume natively with: ${launchCommand} (or interactively via \`pi -r\`)`,
      ].join("\n"),
    };
  }
}

export function createPiAdapter(options?: PiAdapterOptions): PiAdapter {
  return new PiAdapter(options);
}
