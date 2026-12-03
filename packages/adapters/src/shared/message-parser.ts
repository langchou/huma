import {
  type AppendTurnInput,
  type HarnessType,
  type ToolCall,
  type TurnRole,
  type TurnStatus,
} from "@huma/core";
import type { ExportSessionOptions } from "../types.ts";
import { extractTextFromUnknown, normalizeTimestamp, normalizeUsage } from "./utils.ts";

export interface ExtractedMessageParts {
  content: string;
  thinking: string | null;
  toolCalls: ToolCall[];
  toolResultsOnly: boolean;
}

/**
 * Extracts visible text, thinking/reasoning, and tool calls from Anthropic-style block arrays,
 * OpenAI-style `tool_calls` arrays, or plain string content.
 */
export function extractGenericMessageParts(
  raw: Record<string, unknown>,
  options?: ExportSessionOptions,
): ExtractedMessageParts {
  const textParts: string[] = [];
  const thinkingParts: string[] = [];
  const toolCalls: ToolCall[] = [];
  let sawToolResult = false;

  const explicitThinking =
    typeof raw.thinking === "string"
      ? raw.thinking
      : typeof raw.reasoning === "string"
        ? raw.reasoning
        : typeof raw.reasoning_content === "string"
          ? raw.reasoning_content
          : typeof raw.reasoningContent === "string"
            ? raw.reasoningContent
            : null;
  if (explicitThinking && explicitThinking.trim()) {
    thinkingParts.push(explicitThinking.trim());
  }

  const contentVal = raw.content ?? raw.parts ?? raw.text;
  if (typeof contentVal === "string") {
    if (contentVal.trim()) {
      textParts.push(contentVal.trim());
    }
  } else if (Array.isArray(contentVal)) {
    for (const block of contentVal) {
      if (typeof block === "string") {
        if (block.trim()) textParts.push(block.trim());
        continue;
      }
      if (!block || typeof block !== "object") continue;
      const b = block as Record<string, unknown>;
      const bType = typeof b.type === "string" ? b.type.toLowerCase() : "";

      if (
        bType === "thinking" ||
        bType === "reasoning" ||
        bType === "reasoning_text" ||
        bType === "thought"
      ) {
        const t =
          typeof b.thinking === "string"
            ? b.thinking
            : typeof b.text === "string"
              ? b.text
              : typeof b.reasoning === "string"
                ? b.reasoning
                : "";
        if (t.trim()) thinkingParts.push(t.trim());
      } else if (
        bType === "tool_use" ||
        bType === "toolcall" ||
        bType === "tool_call" ||
        bType === "function_call"
      ) {
        const name = typeof b.name === "string" ? b.name.trim() : "";
        if (name) {
          let args: unknown = b.input ?? b.arguments ?? b.args;
          if (typeof args === "string") {
            try {
              args = JSON.parse(args);
            } catch {
              // keep raw string
            }
          }
          toolCalls.push({
            id:
              typeof b.id === "string"
                ? b.id
                : typeof b.call_id === "string"
                  ? b.call_id
                  : undefined,
            name,
            arguments: args,
          });
        }
      } else if (bType === "tool_result" || bType === "function_result") {
        sawToolResult = true;
        if (options?.includeToolResults) {
          const out = extractTextFromUnknown(b.content ?? b.output ?? b.result).trim();
          if (out) textParts.push(out);
        }
      } else {
        const txt =
          typeof b.text === "string"
            ? b.text
            : typeof b.content === "string"
              ? b.content
              : "";
        if (txt.trim()) textParts.push(txt.trim());
      }
    }
  } else if (contentVal && typeof contentVal === "object") {
    const extracted = extractTextFromUnknown(contentVal).trim();
    if (extracted) textParts.push(extracted);
  }

  const rawToolCalls = Array.isArray(raw.toolCalls)
    ? raw.toolCalls
    : Array.isArray(raw.tool_calls)
      ? raw.tool_calls
      : typeof raw.tool_calls === "string"
        ? (() => {
            try {
              const p = JSON.parse(raw.tool_calls);
              return Array.isArray(p) ? p : [];
            } catch {
              return [];
            }
          })()
        : [];

  for (const item of rawToolCalls) {
    if (!item || typeof item !== "object") continue;
    const tc = item as Record<string, unknown>;
    const fn = tc.function && typeof tc.function === "object"
      ? (tc.function as Record<string, unknown>)
      : null;
    const name =
      typeof tc.name === "string" && tc.name.trim()
        ? tc.name.trim()
        : typeof fn?.name === "string" && fn.name.trim()
          ? fn.name.trim()
          : "";
    if (!name) continue;
    let args: unknown = tc.arguments ?? tc.args ?? tc.input ?? fn?.arguments;
    if (typeof args === "string") {
      try {
        args = JSON.parse(args);
      } catch {
        // keep string
      }
    }
    toolCalls.push({
      id: typeof tc.id === "string" ? tc.id : undefined,
      name,
      arguments: args,
      output: tc.output ?? tc.result,
      error: typeof tc.error === "string" ? tc.error : null,
    });
  }

  const content = textParts.join("\n\n").trim();
  const thinking = thinkingParts.length > 0 ? thinkingParts.join("\n\n") : null;
  const toolResultsOnly =
    sawToolResult && !content && !thinking && toolCalls.length === 0;

  return {
    content,
    thinking,
    toolCalls,
    toolResultsOnly,
  };
}

export function normalizeGenericRole(raw: unknown): TurnRole | null {
  if (typeof raw !== "string") return null;
  const lower = raw.trim().toLowerCase();
  if (lower === "user" || lower === "human" || lower === "user_message") return "user";
  if (
    lower === "assistant" ||
    lower === "model" ||
    lower === "bot" ||
    lower === "ai" ||
    lower === "assistant_message"
  ) {
    return "assistant";
  }
  if (lower === "tool" || lower === "tool_result" || lower === "toolresult") return "tool";
  if (lower === "system" || lower === "developer") return "system";
  return null;
}

export function normalizeGenericStatus(raw: unknown): TurnStatus {
  if (typeof raw !== "string") return "completed";
  const lower = raw.trim().toLowerCase();
  if (lower === "error" || lower === "failed") return "error";
  if (lower === "cancelled" || lower === "canceled" || lower === "aborted") return "cancelled";
  if (lower === "in_progress" || lower === "running" || lower === "streaming") {
    return "in_progress";
  }
  return "completed";
}

export interface GenericParsedMessagesResult {
  turns: AppendTurnInput[];
  firstUserText: string | null;
  modelsUsed: string[];
  firstTimestamp: string | null;
  lastTimestamp: string | null;
}

/**
 * Converts a list of heterogeneous JSON message records into canonical `AppendTurnInput[]`.
 */
export function buildTurnsFromGenericRecords(
  harness: HarnessType,
  records: Array<Record<string, unknown>>,
  options?: ExportSessionOptions,
): GenericParsedMessagesResult {
  const turns: AppendTurnInput[] = [];
  const modelsSet = new Set<string>();
  let firstUserText: string | null = null;
  let firstTimestamp: string | null = null;
  let lastTimestamp: string | null = null;
  let seq = 0;

  for (const outer of records) {
    if (!outer || typeof outer !== "object") continue;
    const inner =
      outer.message && typeof outer.message === "object"
        ? (outer.message as Record<string, unknown>)
        : outer;

    const role = normalizeGenericRole(inner.role ?? outer.role ?? outer.type);
    if (!role) continue;
    if (role === "system" && !options?.includeSystemMessages) continue;
    if (role === "tool" && !options?.includeToolResults) continue;

    const ts = normalizeTimestamp(
      outer.timestamp ??
        outer.createdAt ??
        outer.created_at ??
        inner.timestamp ??
        inner.createdAt ??
        inner.created_at,
    );
    if (ts) {
      if (!firstTimestamp) firstTimestamp = ts;
      lastTimestamp = ts;
    }

    const extracted = extractGenericMessageParts(inner, options);
    if (extracted.toolResultsOnly && !options?.includeToolResults) {
      continue;
    }
    if (!extracted.content && !extracted.thinking && extracted.toolCalls.length === 0) {
      continue;
    }

    if (role === "user" && !firstUserText && extracted.content) {
      firstUserText = extracted.content;
    }

    const rawModel = inner.model ?? inner.modelId ?? inner.model_id ?? outer.model ?? outer.modelId;
    const model =
      role === "assistant" && typeof rawModel === "string" && rawModel.trim()
        ? rawModel.trim()
        : null;
    if (model) {
      modelsSet.add(model);
    }

    const usage =
      role === "assistant"
        ? normalizeUsage(inner.usage ?? inner.tokens ?? outer.usage ?? outer.tokens)
        : undefined;

    const isToolOnly = !extracted.content && extracted.toolCalls.length > 0;
    seq += 1;
    turns.push({
      sequence: seq,
      role,
      type: role === "tool" ? "tool_result" : isToolOnly ? "tool_call" : "message",
      sourceHarness: harness,
      createdAt: ts ?? new Date().toISOString(),
      model,
      status: normalizeGenericStatus(inner.status ?? outer.status),
      content:
        extracted.content ||
        (extracted.toolCalls.length > 0
          ? `[Tool calls: ${extracted.toolCalls.map((t) => t.name).join(", ")}]`
          : "[Thinking]"),
      thinking: extracted.thinking,
      toolCalls: extracted.toolCalls.length > 0 ? extracted.toolCalls : undefined,
      usage,
    });
  }

  return {
    turns,
    firstUserText,
    modelsUsed: Array.from(modelsSet).sort(),
    firstTimestamp,
    lastTimestamp,
  };
}
