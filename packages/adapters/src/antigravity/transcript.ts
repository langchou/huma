import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import {
  type AppendTurnInput,
  sha256Hex,
  type TokenUsage,
  type ToolCall,
  type TurnRole,
  type TurnStatus,
  type TurnType,
} from "@huma/core";

export interface RawAntigravityTranscriptEntry {
  step_index?: number;
  source?: string;
  type?: string;
  status?: string;
  created_at?: string;
  model?: string;
  content?: string;
  thinking?: string;
  error?: string;
  input_tokens?: number;
  output_tokens?: number;
  cache_read_tokens?: number;
  tool_calls?: Array<{
    id?: string;
    name?: string;
    args?: Record<string, unknown>;
  }>;
  truncated_fields?: string[];
  media?: unknown;
}

export interface ParseTranscriptOptions {
  conversationId: string;
  includeToolResults?: boolean;
  includeSystemMessages?: boolean;
  maxToolArgChars?: number;
}

export interface ParsedTranscriptResult {
  turns: AppendTurnInput[];
  firstUserPrompt: string | null;
  modelsUsed: string[];
  totalInputTokens: number;
  totalOutputTokens: number;
  totalCacheReadTokens: number;
  firstTimestamp: string | null;
  lastTimestamp: string | null;
  rawLineCount: number;
}

const DEFAULT_MAX_TOOL_ARG_CHARS = 1500;

/**
 * Extracts clean user request content from Antigravity's `<USER_REQUEST>...</USER_REQUEST>` wrapper.
 */
export function extractCleanUserContent(raw: string): string {
  const match = /<USER_REQUEST>\s*([\s\S]*?)\s*<\/USER_REQUEST>/i.exec(raw);
  if (match && match[1] !== undefined) {
    return match[1].trim();
  }
  return raw.trim();
}

function normalizeIsoTimestamp(raw: string | undefined): string {
  if (!raw) {
    return new Date().toISOString();
  }
  const d = new Date(raw);
  if (!Number.isNaN(d.getTime())) {
    return d.toISOString();
  }
  return new Date().toISOString();
}

function mapStatus(raw: string | undefined, isError: boolean): TurnStatus {
  if (isError) return "error";
  const upper = (raw ?? "").toUpperCase();
  if (upper === "ERROR" || upper === "FAILED") return "error";
  if (upper === "CANCELLED" || upper === "CANCELED") return "cancelled";
  if (upper === "RUNNING" || upper === "IN_PROGRESS" || upper === "PENDING") return "in_progress";
  return "completed";
}

function parseToolArgValue(value: unknown, maxChars: number): unknown {
  if (typeof value !== "string") {
    return value;
  }
  const trimmed = value.trim();
  let parsed: unknown = value;
  if (
    (trimmed.startsWith('"') && trimmed.endsWith('"')) ||
    (trimmed.startsWith("{") && trimmed.endsWith("}")) ||
    (trimmed.startsWith("[") && trimmed.endsWith("]")) ||
    trimmed === "true" ||
    trimmed === "false" ||
    /^-?\d+(\.\d+)?$/.test(trimmed)
  ) {
    try {
      parsed = JSON.parse(trimmed);
    } catch {
      parsed = value;
    }
  }

  if (typeof parsed === "string" && parsed.length > maxChars) {
    return `${parsed.slice(0, maxChars)}…[+${parsed.length - maxChars} chars]`;
  }
  return parsed;
}

function normalizeToolCalls(
  rawCalls: RawAntigravityTranscriptEntry["tool_calls"],
  maxChars: number,
): ToolCall[] | undefined {
  if (!Array.isArray(rawCalls) || rawCalls.length === 0) {
    return undefined;
  }
  const calls: ToolCall[] = [];
  for (const call of rawCalls) {
    if (!call?.name) continue;
    let normalizedArgs: Record<string, unknown> | undefined;
    if (call.args && typeof call.args === "object") {
      normalizedArgs = {};
      for (const [k, v] of Object.entries(call.args)) {
        normalizedArgs[k] = parseToolArgValue(v, maxChars);
      }
    }
    calls.push({
      id: call.id,
      name: call.name,
      arguments: normalizedArgs,
    });
  }
  return calls.length > 0 ? calls : undefined;
}

function computeStableAntigravityTurnId(
  conversationId: string,
  stepIndex: number | null,
  lineIndex: number,
  type: string,
  createdAt: string,
): string {
  return sha256Hex(
    JSON.stringify({
      harness: "antigravity",
      conversationId,
      stepIndex,
      lineIndex,
      type,
      createdAt,
    }),
  ).slice(0, 16);
}

export function parseAntigravityTranscriptFiles(
  brainConvDir: string,
  options: ParseTranscriptOptions,
): ParsedTranscriptResult {
  const logsDir = join(brainConvDir, ".system_generated", "logs");
  const compactCandidates = [
    join(logsDir, "transcript.jsonl"),
    join(logsDir, "transcript_full.jsonl"),
    join(brainConvDir, "transcript_full.jsonl"),
    join(brainConvDir, "transcript.jsonl"),
  ];
  const compactPath = compactCandidates.find((p) => existsSync(p));
  const fullPath = existsSync(join(logsDir, "transcript_full.jsonl"))
    ? join(logsDir, "transcript_full.jsonl")
    : join(brainConvDir, "transcript_full.jsonl");

  if (!compactPath) {
    return {
      turns: [],
      firstUserPrompt: null,
      modelsUsed: [],
      totalInputTokens: 0,
      totalOutputTokens: 0,
      totalCacheReadTokens: 0,
      firstTimestamp: null,
      lastTimestamp: null,
      rawLineCount: 0,
    };
  }

  const compactLines = readFileSync(compactPath, "utf-8").split(/\r?\n/);
  let fullLines: string[] | null = null;

  const getFullEntry = (lineIdx: number): RawAntigravityTranscriptEntry | null => {
    if (fullLines === null) {
      fullLines =
        fullPath !== compactPath && existsSync(fullPath)
          ? readFileSync(fullPath, "utf-8").split(/\r?\n/)
          : [];
    }
    const raw = fullLines[lineIdx];
    if (!raw || !raw.trim()) {
      return null;
    }
    try {
      return JSON.parse(raw) as RawAntigravityTranscriptEntry;
    } catch {
      return null;
    }
  };

  const maxToolArgChars = options.maxToolArgChars ?? DEFAULT_MAX_TOOL_ARG_CHARS;
  const turns: AppendTurnInput[] = [];
  const modelsSet = new Set<string>();
  let firstUserPrompt: string | null = null;
  let totalInputTokens = 0;
  let totalOutputTokens = 0;
  let totalCacheReadTokens = 0;
  let firstTimestamp: string | null = null;
  let lastTimestamp: string | null = null;
  let sequence = 0;
  let rawLineCount = 0;

  for (let lineIdx = 0; lineIdx < compactLines.length; lineIdx += 1) {
    const rawLine = compactLines[lineIdx];
    if (!rawLine || !rawLine.trim()) {
      continue;
    }
    rawLineCount += 1;

    let entry: RawAntigravityTranscriptEntry;
    try {
      entry = JSON.parse(rawLine) as RawAntigravityTranscriptEntry;
    } catch {
      // Tolerate partially written trailing lines from live conversations
      continue;
    }

    const rawType = (entry.type ?? "").toUpperCase();
    const truncated = Array.isArray(entry.truncated_fields) ? entry.truncated_fields : [];

    // Resolve full untruncated content or thinking from transcript_full.jsonl when truncated
    if (truncated.includes("content") || truncated.includes("thinking")) {
      const fullEntry = getFullEntry(lineIdx);
      if (fullEntry) {
        if (truncated.includes("content") && typeof fullEntry.content === "string") {
          entry.content = fullEntry.content;
        }
        if (truncated.includes("thinking") && typeof fullEntry.thinking === "string") {
          entry.thinking = fullEntry.thinking;
        }
      }
    }

    // Filter noisy internal steps unless explicitly requested
    if (rawType === "GENERIC" && !options.includeToolResults) {
      continue;
    }
    if (rawType === "SYSTEM_MESSAGE" && !options.includeSystemMessages) {
      continue;
    }

    let role: TurnRole;
    let turnType: TurnType;
    let content = typeof entry.content === "string" ? entry.content : "";
    let isError = false;

    if (rawType === "USER_INPUT" || entry.source === "USER_EXPLICIT") {
      role = "user";
      turnType = "message";
      content = extractCleanUserContent(content);
      if (!firstUserPrompt && content.length > 0) {
        firstUserPrompt = content;
      }
    } else if (rawType === "PLANNER_RESPONSE") {
      role = "assistant";
      const hasVisibleText = content.trim().length > 0;
      const hasTools = Array.isArray(entry.tool_calls) && entry.tool_calls.length > 0;
      turnType = hasVisibleText ? "message" : hasTools ? "tool_call" : "message";
      content = content.trim();
    } else if (rawType === "CHECKPOINT") {
      role = "system";
      turnType = "checkpoint";
      content = content.trim();
    } else if (rawType === "ERROR_MESSAGE") {
      role = "system";
      turnType = "system_event";
      isError = true;
      content = (entry.error ?? content).trim();
    } else if (rawType === "GENERIC") {
      role = "tool";
      turnType = "tool_result";
      content = content.trim();
    } else {
      role = "system";
      turnType = "system_event";
      content = content.trim();
    }

    const toolCalls = normalizeToolCalls(entry.tool_calls, maxToolArgChars);
    const thinking = typeof entry.thinking === "string" && entry.thinking.trim()
      ? entry.thinking.trim()
      : null;

    // Skip completely empty entries with no content, thinking, or tool calls
    if (!content && !thinking && (!toolCalls || toolCalls.length === 0)) {
      continue;
    }

    const createdAt = normalizeIsoTimestamp(entry.created_at);
    if (!firstTimestamp) firstTimestamp = createdAt;
    lastTimestamp = createdAt;

    if (entry.model) {
      modelsSet.add(entry.model);
    }

    let usage: TokenUsage | undefined;
    if (
      typeof entry.input_tokens === "number" ||
      typeof entry.output_tokens === "number" ||
      typeof entry.cache_read_tokens === "number"
    ) {
      const inputTokens = entry.input_tokens ?? 0;
      const outputTokens = entry.output_tokens ?? 0;
      const cacheReadTokens = entry.cache_read_tokens ?? 0;
      totalInputTokens += inputTokens;
      totalOutputTokens += outputTokens;
      totalCacheReadTokens += cacheReadTokens;
      usage = {
        inputTokens: entry.input_tokens,
        outputTokens: entry.output_tokens,
        cacheReadTokens: entry.cache_read_tokens,
        totalTokens: inputTokens + outputTokens,
      };
    }

    const stepIndex = typeof entry.step_index === "number" ? entry.step_index : null;
    sequence += 1;

    turns.push({
      id: computeStableAntigravityTurnId(
        options.conversationId,
        stepIndex,
        lineIdx,
        rawType || "UNKNOWN",
        createdAt,
      ),
      sequence,
      stepIndex,
      role,
      type: turnType,
      sourceHarness: "antigravity",
      createdAt,
      model: entry.model ?? null,
      status: mapStatus(entry.status, isError),
      content,
      thinking,
      toolCalls,
      usage,
      metadata: {
        antigravityType: rawType,
        antigravitySource: entry.source ?? null,
      },
    });
  }

  return {
    turns,
    firstUserPrompt,
    modelsUsed: Array.from(modelsSet),
    totalInputTokens,
    totalOutputTokens,
    totalCacheReadTokens,
    firstTimestamp,
    lastTimestamp,
    rawLineCount,
  };
}
