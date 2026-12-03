import { createHash, randomUUID } from "node:crypto";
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
import { dirname, join, resolve } from "node:path";
import {
  type AppendTurnInput,
  type HistoricalSessionSnapshot,
  isMacOsTccProtectedPath,
  materializeHandoffBundle,
  type TokenUsage,
  type ToolCall,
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

export interface KimiAdapterOptions {
  homeDir?: string;
  kimiDir?: string;
  env?: Record<string, string | undefined>;
}

interface KimiWorkDirMeta {
  path: string;
  kaos?: string;
  last_session_id?: string | null;
}

interface KimiMetadataFile {
  work_dirs?: KimiWorkDirMeta[];
}

interface KimiSessionStateFile {
  version?: number;
  custom_title?: string | null;
  title?: string | null;
  title_generated?: boolean;
  archived?: boolean;
  wire_mtime?: number | null;
  work_dir?: string | null;
  cwd?: string | null;
  additional_dirs?: string[];
}

interface KimiContentPart {
  type?: string;
  text?: string;
  think?: string;
  encrypted?: string | null;
}

interface KimiRawToolCall {
  type?: string;
  id?: string;
  name?: string;
  arguments?: unknown;
  function?: {
    name?: string;
    arguments?: string | null;
  };
}

interface KimiContextEntry {
  role?: string;
  name?: string | null;
  content?: string | KimiContentPart[] | null;
  tool_calls?: KimiRawToolCall[] | null;
  tool_call_id?: string | null;
  token_count?: number;
  id?: number;
}

interface KimiWireRecord {
  type?: string;
  protocol_version?: string;
  timestamp?: number;
  message?: {
    type?: string;
    payload?: Record<string, unknown>;
  };
}

interface ParsedKimiWireInfo {
  turnTimestampsIso: string[];
  firstTurnUserText: string | null;
  firstTimestampIso: string | null;
  lastTimestampIso: string | null;
  modelsUsed: string[];
  fallbackTurns: AppendTurnInput[];
}

export interface ParsedKimiSession {
  sessionId: string;
  sessionDir: string;
  workDirKey: string;
  cwd: string | null;
  title: string;
  turns: AppendTurnInput[];
  modelsUsed: string[];
  firstTimestamp: string | null;
  lastTimestamp: string | null;
  archived: boolean;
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

/**
 * Computes Moonshot Kimi CLI's `sessions/<workdir-hash>/` directory key:
 * UTF-8 MD5 hex digest of the canonical working directory path (prefixed with `<kaos>_` when non-local).
 */
export function encodeKimiWorkDirHash(workDirPath: string, kaos = "local"): string {
  const canonical = canonicalizePath(workDirPath);
  const hash = createHash("md5").update(canonical, "utf-8").digest("hex");
  return kaos === "local" ? hash : `${kaos}_${hash}`;
}

function rawMd5Hex(input: string): string {
  return createHash("md5").update(input, "utf-8").digest("hex");
}

function writeFileAtomic(targetPath: string, content: string): void {
  mkdirSync(dirname(targetPath), { recursive: true });
  const tmpPath = `${targetPath}.huma-tmp-${process.pid}-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
  writeFileSync(tmpPath, content, "utf-8");
  renameSync(tmpPath, targetPath);
}

const SAFE_KIMI_SESSION_ID_REGEX = /^[A-Za-z0-9][A-Za-z0-9._-]*$/;

export function sanitizeKimiSessionId(rawId: string): string {
  const trimmed = rawId.trim();
  if (
    !trimmed ||
    trimmed === "." ||
    trimmed === ".." ||
    trimmed.includes("..") ||
    !SAFE_KIMI_SESSION_ID_REGEX.test(trimmed)
  ) {
    throw new Error(`Invalid Kimi session ID: "${rawId}"`);
  }
  return trimmed;
}

function unixSecondsToIso(ts: unknown): string | null {
  if (typeof ts !== "number" || !Number.isFinite(ts) || ts <= 0) {
    return null;
  }
  // Distinguish seconds vs milliseconds
  const ms = ts > 1e12 ? ts : ts * 1000;
  const d = new Date(ms);
  return Number.isNaN(d.getTime()) ? null : d.toISOString();
}

function extractKimiParts(content: unknown): { text: string; thinking: string | null } {
  if (typeof content === "string") {
    return { text: content.trim(), thinking: null };
  }
  if (!Array.isArray(content)) {
    return { text: "", thinking: null };
  }
  const textParts: string[] = [];
  const thinkParts: string[] = [];
  for (const part of content) {
    if (!part || typeof part !== "object") continue;
    const p = part as KimiContentPart;
    if (p.type === "text" && typeof p.text === "string" && p.text.trim()) {
      textParts.push(p.text.trim());
    } else if (p.type === "think" && typeof p.think === "string" && p.think.trim()) {
      thinkParts.push(p.think.trim());
    } else if (!p.type && typeof p.text === "string" && p.text.trim()) {
      textParts.push(p.text.trim());
    }
  }
  return {
    text: textParts.join("\n\n").trim(),
    thinking: thinkParts.length > 0 ? thinkParts.join("\n\n") : null,
  };
}

function parseToolCallArgs(rawArgs: unknown): unknown {
  if (typeof rawArgs !== "string") {
    return rawArgs;
  }
  const trimmed = rawArgs.trim();
  if (!trimmed) return {};
  try {
    return JSON.parse(trimmed);
  } catch {
    return rawArgs;
  }
}

function isSyntheticCheckpointUserPrompt(text: string): boolean {
  return /^<system>\s*CHECKPOINT\s+\d+\s*<\/system>$/i.test(text.trim());
}

function loadKimiWorkDirMap(kimiDir: string): Map<string, string> {
  const map = new Map<string, string>();
  const metaPath = join(kimiDir, "kimi.json");
  if (!existsSync(metaPath)) {
    return map;
  }
  try {
    const parsed = JSON.parse(readFileSync(metaPath, "utf-8")) as KimiMetadataFile;
    if (Array.isArray(parsed.work_dirs)) {
      for (const wd of parsed.work_dirs) {
        if (!wd || typeof wd.path !== "string" || !wd.path.trim()) continue;
        const rawPath = wd.path.trim();
        const kaos = typeof wd.kaos === "string" && wd.kaos.trim() ? wd.kaos.trim() : "local";
        const rawHash = rawMd5Hex(rawPath);
        const canonHash = encodeKimiWorkDirHash(rawPath, "local");
        map.set(rawHash, rawPath);
        map.set(canonHash, rawPath);
        if (kaos !== "local") {
          map.set(`${kaos}_${rawHash}`, rawPath);
          map.set(`${kaos}_${canonHash}`, rawPath);
        }
      }
    }
  } catch {
    // Ignore malformed kimi.json
  }
  return map;
}

function upsertKimiWorkDirMeta(kimiDir: string, workDirPath: string, sessionId: string): void {
  const metaPath = join(kimiDir, "kimi.json");
  let workDirs: KimiWorkDirMeta[] = [];
  let extraFields: Record<string, unknown> = {};

  if (existsSync(metaPath)) {
    try {
      const parsed = JSON.parse(readFileSync(metaPath, "utf-8")) as Record<string, unknown>;
      if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
        const { work_dirs, ...rest } = parsed;
        extraFields = rest;
        if (Array.isArray(work_dirs)) {
          workDirs = work_dirs.filter(
            (item): item is KimiWorkDirMeta =>
              Boolean(item && typeof item === "object" && typeof (item as KimiWorkDirMeta).path === "string"),
          );
        }
      }
    } catch {
      workDirs = [];
    }
  }

  const canonical = canonicalizePath(workDirPath);
  const existing = workDirs.find(
    (wd) => (wd.kaos ?? "local") === "local" && canonicalizePath(wd.path) === canonical,
  );
  if (existing) {
    existing.path = canonical;
    existing.kaos = "local";
    existing.last_session_id = sessionId;
  } else {
    workDirs.push({
      path: canonical,
      kaos: "local",
      last_session_id: sessionId,
    });
  }

  writeFileAtomic(
    metaPath,
    `${JSON.stringify({ ...extraFields, work_dirs: workDirs }, null, 2)}\n`,
  );
}

function readKimiSessionState(sessionDir: string): {
  title: string | null;
  archived: boolean;
  wireMtimeIso: string | null;
  workDir: string | null;
} {
  let title: string | null = null;
  let archived = false;
  let wireMtimeIso: string | null = null;
  let workDir: string | null = null;

  const statePath = join(sessionDir, "state.json");
  if (existsSync(statePath)) {
    try {
      const state = JSON.parse(readFileSync(statePath, "utf-8")) as KimiSessionStateFile;
      if (typeof state.custom_title === "string" && state.custom_title.trim()) {
        title = state.custom_title.trim();
      } else if (
        typeof state.title === "string" &&
        state.title.trim() &&
        state.title.trim() !== "Untitled"
      ) {
        title = state.title.trim();
      }
      if (typeof state.archived === "boolean") {
        archived = state.archived;
      }
      if (typeof state.wire_mtime === "number") {
        wireMtimeIso = unixSecondsToIso(state.wire_mtime);
      }
      if (typeof state.work_dir === "string" && state.work_dir.trim()) {
        workDir = state.work_dir.trim();
      } else if (typeof state.cwd === "string" && state.cwd.trim()) {
        workDir = state.cwd.trim();
      }
    } catch {
      // Ignore malformed state.json
    }
  }

  const legacyMetaPath = join(sessionDir, "metadata.json");
  if (!title && existsSync(legacyMetaPath)) {
    try {
      const legacy = JSON.parse(readFileSync(legacyMetaPath, "utf-8")) as KimiSessionStateFile;
      if (
        typeof legacy.title === "string" &&
        legacy.title.trim() &&
        legacy.title.trim() !== "Untitled"
      ) {
        title = legacy.title.trim();
      }
      if (!workDir && typeof legacy.work_dir === "string" && legacy.work_dir.trim()) {
        workDir = legacy.work_dir.trim();
      }
    } catch {
      // Ignore malformed metadata.json
    }
  }

  return { title, archived, wireMtimeIso, workDir };
}

function findSessionWireFile(sessionDir: string): string | null {
  const direct = join(sessionDir, "wire.jsonl");
  if (existsSync(direct)) return direct;
  const mainAgentWire = join(sessionDir, "agents", "main", "wire.jsonl");
  if (existsSync(mainAgentWire)) return mainAgentWire;
  return null;
}

function parseKimiWireFile(wirePath: string | null): ParsedKimiWireInfo {
  const info: ParsedKimiWireInfo = {
    turnTimestampsIso: [],
    firstTurnUserText: null,
    firstTimestampIso: null,
    lastTimestampIso: null,
    modelsUsed: [],
    fallbackTurns: [],
  };
  if (!wirePath || !existsSync(wirePath)) {
    return info;
  }

  const lines = readFileSync(wirePath, "utf-8").split(/\r?\n/);
  const modelsSet = new Set<string>();
  let pendingTexts: string[] = [];
  let pendingThinks: string[] = [];
  let pendingToolCalls: ToolCall[] = [];
  const toolById = new Map<string, ToolCall>();
  let pendingModel: string | null = null;
  let pendingUsage: TokenUsage | undefined;
  let pendingAssistantTs: string | null = null;

  const flushFallbackAssistant = (): void => {
    const content = pendingTexts.join("").trim();
    const thinking = pendingThinks.length > 0 ? pendingThinks.join("").trim() : null;
    if (!content && !thinking && pendingToolCalls.length === 0) {
      return;
    }
    const isToolOnly = !content && pendingToolCalls.length > 0;
    info.fallbackTurns.push({
      sequence: info.fallbackTurns.length + 1,
      role: "assistant",
      type: isToolOnly ? "tool_call" : "message",
      sourceHarness: "kimi",
      createdAt: pendingAssistantTs ?? info.lastTimestampIso ?? new Date().toISOString(),
      model: pendingModel,
      content: content || `[Tool calls: ${pendingToolCalls.map((t) => t.name).join(", ")}]`,
      thinking,
      toolCalls: pendingToolCalls.length > 0 ? [...pendingToolCalls] : undefined,
      usage: pendingUsage,
    });
    pendingTexts = [];
    pendingThinks = [];
    pendingToolCalls = [];
    pendingUsage = undefined;
    pendingAssistantTs = null;
  };

  for (const line of lines) {
    const trimmed = line.trim();
    if (!trimmed) continue;
    let record: KimiWireRecord;
    try {
      record = JSON.parse(trimmed) as KimiWireRecord;
    } catch {
      continue;
    }

    if (record.type === "metadata") {
      continue;
    }

    const tsIso = unixSecondsToIso(record.timestamp);
    if (tsIso) {
      if (!info.firstTimestampIso) info.firstTimestampIso = tsIso;
      info.lastTimestampIso = tsIso;
    }

    const msgType = record.message?.type;
    const payload = record.message?.payload ?? {};
    if (!msgType) continue;

    if (msgType === "TurnBegin" || msgType === "SteerInput") {
      flushFallbackAssistant();
      const { text } = extractKimiParts(payload.user_input);
      if (tsIso) {
        info.turnTimestampsIso.push(tsIso);
      }
      if (text && !isSyntheticCheckpointUserPrompt(text)) {
        if (!info.firstTurnUserText) {
          info.firstTurnUserText = text;
        }
        info.fallbackTurns.push({
          sequence: info.fallbackTurns.length + 1,
          role: "user",
          type: "message",
          sourceHarness: "kimi",
          createdAt: tsIso ?? new Date().toISOString(),
          content: text,
        });
      }
      continue;
    }

    if (msgType === "StatusUpdate") {
      if (typeof payload.model === "string" && payload.model.trim()) {
        pendingModel = payload.model.trim();
        modelsSet.add(pendingModel);
      } else if (typeof payload.model_name === "string" && payload.model_name.trim()) {
        pendingModel = payload.model_name.trim();
        modelsSet.add(pendingModel);
      }
      const tu = payload.token_usage as Record<string, unknown> | undefined;
      if (tu && typeof tu === "object") {
        const inputOther = typeof tu.input_other === "number" ? tu.input_other : 0;
        const inputCacheRead = typeof tu.input_cache_read === "number" ? tu.input_cache_read : 0;
        const inputTokens =
          typeof tu.input_tokens === "number"
            ? tu.input_tokens
            : inputOther + inputCacheRead > 0
              ? inputOther + inputCacheRead
              : undefined;
        const outputTokens =
          typeof tu.output === "number"
            ? tu.output
            : typeof tu.output_tokens === "number"
              ? tu.output_tokens
              : undefined;
        if (inputTokens !== undefined || outputTokens !== undefined) {
          pendingUsage = {
            inputTokens,
            outputTokens,
            cacheReadTokens: inputCacheRead > 0 ? inputCacheRead : undefined,
            totalTokens: (inputTokens ?? 0) + (outputTokens ?? 0),
          };
        }
      }
      continue;
    }

    if (msgType === "TextPart" && typeof payload.text === "string") {
      if (!pendingAssistantTs && tsIso) pendingAssistantTs = tsIso;
      pendingTexts.push(payload.text);
      continue;
    }

    if (msgType === "ThinkPart" && typeof payload.think === "string") {
      if (!pendingAssistantTs && tsIso) pendingAssistantTs = tsIso;
      pendingThinks.push(payload.think);
      continue;
    }

    if (msgType === "ContentPart") {
      if (!pendingAssistantTs && tsIso) pendingAssistantTs = tsIso;
      if (payload.type === "text" && typeof payload.text === "string") {
        pendingTexts.push(payload.text);
      } else if (payload.type === "think" && typeof payload.think === "string") {
        pendingThinks.push(payload.think);
      }
      continue;
    }

    if (msgType === "ToolCall") {
      if (!pendingAssistantTs && tsIso) pendingAssistantTs = tsIso;
      const fn = payload.function as { name?: string; arguments?: unknown } | undefined;
      const name = fn?.name ?? (typeof payload.name === "string" ? payload.name : "");
      if (name) {
        const tc: ToolCall = {
          id: typeof payload.id === "string" ? payload.id : undefined,
          name,
          arguments: parseToolCallArgs(fn?.arguments ?? payload.arguments),
        };
        pendingToolCalls.push(tc);
        if (tc.id) {
          toolById.set(tc.id, tc);
        }
      }
      continue;
    }

    if (msgType === "ToolResult") {
      const tcId = typeof payload.tool_call_id === "string" ? payload.tool_call_id : undefined;
      const retVal = payload.return_value as
        | { output?: unknown; message?: unknown; is_error?: boolean }
        | undefined;
      if (tcId && toolById.has(tcId) && retVal) {
        const targetTc = toolById.get(tcId)!;
        const output = retVal.output ?? retVal.message;
        if (output !== undefined) {
          targetTc.output = output;
        }
        if (retVal.is_error && typeof retVal.message === "string") {
          targetTc.error = retVal.message;
        }
      }
      continue;
    }

    if (msgType === "StepBegin" || msgType === "TurnEnd") {
      flushFallbackAssistant();
    }
  }

  flushFallbackAssistant();
  info.modelsUsed = Array.from(modelsSet).sort();
  return info;
}

function deriveKimiTitle(
  explicitTitle: string | null,
  firstUserText: string | null,
  sessionId: string,
): string {
  if (explicitTitle && explicitTitle.trim().length > 0 && explicitTitle.trim() !== "Untitled") {
    return explicitTitle.trim();
  }
  if (firstUserText) {
    const firstLine = firstUserText.split(/\r?\n/)[0]?.trim() ?? "";
    if (firstLine.length > 0) {
      return firstLine.length > 72 ? `${firstLine.slice(0, 71)}…` : firstLine;
    }
  }
  return `Kimi Session ${sessionId.slice(0, 8)}`;
}

export function parseKimiSessionDir(
  sessionDir: string,
  workDirKey: string,
  resolvedWorkDir: string | null,
  options?: ExportSessionOptions,
): ParsedKimiSession {
  const sessionId = resolve(sessionDir).split(/[\\/]/).pop() ?? "unknown";
  const stateInfo = readKimiSessionState(sessionDir);
  const cwd = resolvedWorkDir ?? stateInfo.workDir;
  const wirePath = findSessionWireFile(sessionDir);
  const wireInfo = parseKimiWireFile(wirePath);
  const contextPath = join(sessionDir, "context.jsonl");

  const fallbackMtimeIso = existsSync(contextPath)
    ? statSync(contextPath).mtime.toISOString()
    : wirePath && existsSync(wirePath)
      ? statSync(wirePath).mtime.toISOString()
      : (stateInfo.wireMtimeIso ?? new Date().toISOString());

  if (!existsSync(contextPath)) {
    const turns = wireInfo.fallbackTurns;
    const firstUser =
      turns.find((t) => t.role === "user")?.content ?? wireInfo.firstTurnUserText ?? null;
    return {
      sessionId,
      sessionDir,
      workDirKey,
      cwd,
      title: deriveKimiTitle(stateInfo.title, firstUser, sessionId),
      turns,
      modelsUsed: wireInfo.modelsUsed,
      firstTimestamp: wireInfo.firstTimestampIso ?? fallbackMtimeIso,
      lastTimestamp: wireInfo.lastTimestampIso ?? stateInfo.wireMtimeIso ?? fallbackMtimeIso,
      archived: stateInfo.archived,
    };
  }

  const lines = readFileSync(contextPath, "utf-8").split(/\r?\n/);
  const turns: AppendTurnInput[] = [];
  const toolCallById = new Map<string, ToolCall>();
  let firstUserText: string | null = null;
  let userTurnIdx = 0;
  let currentTurnIso = wireInfo.firstTimestampIso ?? fallbackMtimeIso;
  let seq = 0;

  for (const line of lines) {
    const trimmed = line.trim();
    if (!trimmed) continue;

    let entry: KimiContextEntry;
    try {
      entry = JSON.parse(trimmed) as KimiContextEntry;
    } catch {
      continue;
    }

    const role = entry.role;
    if (typeof role !== "string") continue;

    if (role === "_system_prompt") {
      if (options?.includeSystemMessages && typeof entry.content === "string" && entry.content.trim()) {
        seq += 1;
        turns.push({
          sequence: seq,
          role: "system",
          type: "system_event",
          sourceHarness: "kimi",
          createdAt: currentTurnIso,
          content: entry.content.trim(),
        });
      }
      continue;
    }

    if (role === "_checkpoint") {
      continue;
    }

    if (role === "_usage") {
      if (typeof entry.token_count === "number" && entry.token_count > 0) {
        for (let i = turns.length - 1; i >= 0; i -= 1) {
          if (turns[i]!.role === "assistant") {
            if (!turns[i]!.usage) {
              turns[i]!.usage = { totalTokens: entry.token_count };
            } else if (turns[i]!.usage!.totalTokens === undefined) {
              turns[i]!.usage!.totalTokens = entry.token_count;
            }
            break;
          }
        }
      }
      continue;
    }

    if (role === "user") {
      const { text } = extractKimiParts(entry.content);
      if (!text) continue;
      if (isSyntheticCheckpointUserPrompt(text) && !options?.includeSystemMessages) {
        continue;
      }
      if (wireInfo.turnTimestampsIso[userTurnIdx]) {
        currentTurnIso = wireInfo.turnTimestampsIso[userTurnIdx]!;
      }
      userTurnIdx += 1;

      if (!firstUserText && !isSyntheticCheckpointUserPrompt(text)) {
        firstUserText = text;
      }

      seq += 1;
      turns.push({
        sequence: seq,
        role: "user",
        type: "message",
        sourceHarness: "kimi",
        createdAt: currentTurnIso,
        content: text,
      });
      continue;
    }

    if (role === "assistant") {
      const { text, thinking } = extractKimiParts(entry.content);
      const toolCalls: ToolCall[] = [];
      if (Array.isArray(entry.tool_calls)) {
        for (const rawTc of entry.tool_calls) {
          if (!rawTc || typeof rawTc !== "object") continue;
          const name = rawTc.function?.name ?? rawTc.name;
          if (!name || typeof name !== "string") continue;
          const tc: ToolCall = {
            id: typeof rawTc.id === "string" ? rawTc.id : undefined,
            name,
            arguments: parseToolCallArgs(rawTc.function?.arguments ?? rawTc.arguments),
          };
          toolCalls.push(tc);
          if (tc.id) {
            toolCallById.set(tc.id, tc);
          }
        }
      }

      if (!text && !thinking && toolCalls.length === 0) {
        continue;
      }

      seq += 1;
      const isToolOnly = !text && toolCalls.length > 0;
      turns.push({
        sequence: seq,
        role: "assistant",
        type: isToolOnly ? "tool_call" : "message",
        sourceHarness: "kimi",
        createdAt: currentTurnIso,
        model: wireInfo.modelsUsed[0] ?? null,
        content: text || `[Tool calls: ${toolCalls.map((t) => t.name).join(", ")}]`,
        thinking,
        toolCalls: toolCalls.length > 0 ? toolCalls : undefined,
      });
      continue;
    }

    if (role === "tool") {
      const { text } = extractKimiParts(entry.content);
      const tcId = typeof entry.tool_call_id === "string" ? entry.tool_call_id : undefined;
      if (tcId && toolCallById.has(tcId) && text) {
        toolCallById.get(tcId)!.output = text;
      }
      if (options?.includeToolResults && text) {
        seq += 1;
        turns.push({
          sequence: seq,
          role: "tool",
          type: "tool_result",
          sourceHarness: "kimi",
          createdAt: currentTurnIso,
          content: text,
        });
      }
    }
  }

  // Fall back to wire.jsonl turns if context.jsonl had only metadata lines
  const finalTurns = turns.length > 0 ? turns : wireInfo.fallbackTurns;
  const resolvedFirstUser =
    firstUserText ??
    finalTurns.find((t) => t.role === "user")?.content ??
    wireInfo.firstTurnUserText;

  return {
    sessionId,
    sessionDir,
    workDirKey,
    cwd,
    title: deriveKimiTitle(stateInfo.title, resolvedFirstUser, sessionId),
    turns: finalTurns,
    modelsUsed: wireInfo.modelsUsed,
    firstTimestamp: wireInfo.firstTimestampIso ?? finalTurns[0]?.createdAt ?? fallbackMtimeIso,
    lastTimestamp:
      wireInfo.lastTimestampIso ??
      stateInfo.wireMtimeIso ??
      finalTurns[finalTurns.length - 1]?.createdAt ??
      fallbackMtimeIso,
    archived: stateInfo.archived,
  };
}

function synthesizeKimiContext(parsed: ParsedKimiSession): string {
  const lines: string[] = [
    `# ${parsed.title}`,
    "",
    `- **Source Harness**: \`kimi\``,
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

function isoToUnixSeconds(iso: string): number {
  const ms = Date.parse(iso);
  if (Number.isNaN(ms)) {
    return Date.now() / 1000;
  }
  return ms / 1000;
}

function isSyntheticToolPlaceholder(content: string): boolean {
  return /^\[Tool calls?:\s*[^\]]+\]$/.test(content.trim());
}

function writeKimiNativeSession(
  sessionDir: string,
  snapshot: HistoricalSessionSnapshot,
): string {
  mkdirSync(sessionDir, { recursive: true });
  const contextLines: string[] = [];
  const wireLines: string[] = [
    JSON.stringify({
      type: "metadata",
      protocol_version: "1.3",
    }),
  ];

  let checkpointId = 0;
  let stepNumber = 0;
  let lastUnixTs = isoToUnixSeconds(snapshot.meta.updatedAt || new Date().toISOString());
  let openTurnInWire = false;

  for (const turn of snapshot.turns) {
    const tsSec = isoToUnixSeconds(turn.createdAt);
    lastUnixTs = tsSec;

    if (turn.role === "user") {
      if (openTurnInWire) {
        wireLines.push(
          JSON.stringify({
            timestamp: tsSec,
            message: { type: "TurnEnd", payload: {} },
          }),
        );
      }

      contextLines.push(JSON.stringify({ role: "_checkpoint", id: checkpointId }));
      checkpointId += 1;

      contextLines.push(
        JSON.stringify({
          role: "user",
          content: turn.content,
        }),
      );

      wireLines.push(
        JSON.stringify({
          timestamp: tsSec,
          message: {
            type: "TurnBegin",
            payload: { user_input: turn.content },
          },
        }),
      );
      openTurnInWire = true;
      stepNumber = 0;
      continue;
    }

    if (turn.role === "assistant") {
      stepNumber += 1;
      wireLines.push(
        JSON.stringify({
          timestamp: tsSec,
          message: {
            type: "StepBegin",
            payload: { n: stepNumber },
          },
        }),
      );

      if (turn.model || turn.usage) {
        const statusPayload: Record<string, unknown> = {};
        if (turn.model) {
          statusPayload.model = turn.model;
        }
        if (turn.usage) {
          statusPayload.token_usage = {
            input_other: Math.max(
              0,
              (turn.usage.inputTokens ?? 0) - (turn.usage.cacheReadTokens ?? 0),
            ),
            input_cache_read: turn.usage.cacheReadTokens ?? 0,
            output: turn.usage.outputTokens ?? 0,
          };
        }
        wireLines.push(
          JSON.stringify({
            timestamp: tsSec,
            message: {
              type: "StatusUpdate",
              payload: statusPayload,
            },
          }),
        );
      }

      const contentParts: Array<Record<string, unknown>> = [];
      if (turn.thinking) {
        contentParts.push({ type: "think", think: turn.thinking });
        wireLines.push(
          JSON.stringify({
            timestamp: tsSec,
            message: {
              type: "ThinkPart",
              payload: { type: "think", think: turn.thinking },
            },
          }),
        );
      }

      const visibleText =
        turn.toolCalls && turn.toolCalls.length > 0 && isSyntheticToolPlaceholder(turn.content)
          ? ""
          : turn.content;

      if (visibleText.trim().length > 0) {
        contentParts.push({ type: "text", text: visibleText });
        wireLines.push(
          JSON.stringify({
            timestamp: tsSec,
            message: {
              type: "TextPart",
              payload: { type: "text", text: visibleText },
            },
          }),
        );
      }

      const serializedToolCalls: Array<{
        type: "function";
        id: string;
        function: { name: string; arguments: string };
      }> = [];
      const pendingToolOutputs: Array<{ id: string; output: string; isError: boolean }> = [];

      if (turn.toolCalls && turn.toolCalls.length > 0) {
        for (let idx = 0; idx < turn.toolCalls.length; idx += 1) {
          const tc = turn.toolCalls[idx]!;
          const callId = tc.id ?? `call_${turn.sequence}_${idx + 1}`;
          const argsStr =
            typeof tc.arguments === "string"
              ? tc.arguments
              : JSON.stringify(tc.arguments ?? {});
          serializedToolCalls.push({
            type: "function",
            id: callId,
            function: {
              name: tc.name,
              arguments: argsStr,
            },
          });
          wireLines.push(
            JSON.stringify({
              timestamp: tsSec,
              message: {
                type: "ToolCall",
                payload: {
                  type: "function",
                  id: callId,
                  function: {
                    name: tc.name,
                    arguments: argsStr,
                  },
                },
              },
            }),
          );

          const outText =
            tc.output !== undefined
              ? typeof tc.output === "string"
                ? tc.output
                : JSON.stringify(tc.output)
              : (tc.error ?? "OK");
          pendingToolOutputs.push({
            id: callId,
            output: outText,
            isError: Boolean(tc.error),
          });
        }
      }

      const assistantRecord: Record<string, unknown> = {
        role: "assistant",
        content:
          contentParts.length === 1 && contentParts[0]!.type === "text"
            ? contentParts[0]!.text
            : contentParts,
      };
      if (serializedToolCalls.length > 0) {
        assistantRecord.tool_calls = serializedToolCalls;
      }
      contextLines.push(JSON.stringify(assistantRecord));

      for (const toolOut of pendingToolOutputs) {
        contextLines.push(
          JSON.stringify({
            role: "tool",
            tool_call_id: toolOut.id,
            content: toolOut.output,
          }),
        );
        wireLines.push(
          JSON.stringify({
            timestamp: tsSec,
            message: {
              type: "ToolResult",
              payload: {
                tool_call_id: toolOut.id,
                return_value: {
                  is_error: toolOut.isError,
                  output: toolOut.output,
                  message: toolOut.isError ? toolOut.output : "",
                  display: [],
                },
              },
            },
          }),
        );
      }

      if (turn.usage?.totalTokens && turn.usage.totalTokens > 0) {
        contextLines.push(
          JSON.stringify({
            role: "_usage",
            token_count: turn.usage.totalTokens,
          }),
        );
      }
    }
  }

  if (openTurnInWire) {
    wireLines.push(
      JSON.stringify({
        timestamp: lastUnixTs,
        message: { type: "TurnEnd", payload: {} },
      }),
    );
  }

  const contextFile = join(sessionDir, "context.jsonl");
  const wireFile = join(sessionDir, "wire.jsonl");
  const stateFile = join(sessionDir, "state.json");

  writeFileAtomic(contextFile, `${contextLines.join("\n")}\n`);
  writeFileAtomic(wireFile, `${wireLines.join("\n")}\n`);
  writeFileAtomic(
    stateFile,
    `${JSON.stringify(
      {
        version: 1,
        approval: {
          yolo: false,
          afk: false,
          auto_approve_actions: [],
        },
        additional_dirs: [],
        custom_title: snapshot.meta.title,
        title_generated: true,
        title_generate_attempts: 1,
        plan_mode: false,
        plan_session_id: null,
        plan_slug: null,
        wire_mtime: lastUnixTs,
        archived: false,
        archived_at: null,
        auto_archive_exempt: false,
        todos: [],
      },
      null,
      2,
    )}\n`,
  );

  return contextFile;
}

export class KimiAdapter implements HarnessAdapter {
  readonly id = "kimi" as const;
  readonly displayName = "Kimi CLI";

  readonly kimiDir: string;
  readonly sessionsDir: string;
  private readonly fallbackKimiCodeDir: string | null;

  constructor(options?: KimiAdapterOptions) {
    const baseHome = options?.homeDir ?? homedir();
    const envShareDir =
      options?.env?.KIMI_SHARE_DIR?.trim() || options?.env?.KIMI_CODE_HOME?.trim();
    const dotKimi = join(baseHome, ".kimi");
    const dotKimiCode = join(baseHome, ".kimi-code");

    if (options?.kimiDir) {
      this.kimiDir = resolve(options.kimiDir);
      this.fallbackKimiCodeDir = null;
    } else if (envShareDir) {
      this.kimiDir = resolve(envShareDir);
      this.fallbackKimiCodeDir = null;
    } else if (existsSync(dotKimi)) {
      this.kimiDir = dotKimi;
      this.fallbackKimiCodeDir = existsSync(dotKimiCode) ? dotKimiCode : null;
    } else if (existsSync(dotKimiCode)) {
      this.kimiDir = dotKimiCode;
      this.fallbackKimiCodeDir = null;
    } else {
      this.kimiDir = dotKimi;
      this.fallbackKimiCodeDir = dotKimiCode;
    }

    this.sessionsDir = join(this.kimiDir, "sessions");
  }

  async detect(): Promise<HarnessDetectionResult> {
    const candidateRoots = [
      this.kimiDir,
      ...(this.fallbackKimiCodeDir ? [this.fallbackKimiCodeDir] : []),
    ];

    for (const root of candidateRoots) {
      const sessions = join(root, "sessions");
      if (existsSync(sessions)) {
        return {
          harness: this.id,
          displayName: this.displayName,
          detected: true,
          dataDir: sessions,
        };
      }
      if (existsSync(root)) {
        return {
          harness: this.id,
          displayName: this.displayName,
          detected: true,
          dataDir: root,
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

  private collectAllSessionDirs(projectHint?: string | null): Array<{
    sessionDir: string;
    workDirKey: string;
    resolvedWorkDir: string | null;
  }> {
    const roots = [
      this.kimiDir,
      ...(this.fallbackKimiCodeDir && this.fallbackKimiCodeDir !== this.kimiDir
        ? [this.fallbackKimiCodeDir]
        : []),
    ];

    const hintHashes = new Set<string>();
    let canonicalHint: string | null = null;
    if (projectHint) {
      canonicalHint = canonicalizePath(projectHint);
      hintHashes.add(encodeKimiWorkDirHash(canonicalHint));
      hintHashes.add(rawMd5Hex(resolve(projectHint)));
    }

    const found: Array<{
      sessionDir: string;
      workDirKey: string;
      resolvedWorkDir: string | null;
    }> = [];

    for (const root of roots) {
      const sessionsRoot = join(root, "sessions");
      if (!existsSync(sessionsRoot)) continue;
      const workDirMap = loadKimiWorkDirMap(root);

      for (const workDirEntry of readdirSync(sessionsRoot, { withFileTypes: true })) {
        if (!workDirEntry.isDirectory() || workDirEntry.name.startsWith(".")) continue;
        const workDirKey = workDirEntry.name;
        const workDirGroupPath = join(sessionsRoot, workDirKey);
        const mappedWorkDir =
          workDirMap.get(workDirKey) ??
          (canonicalHint && hintHashes.has(workDirKey) ? canonicalHint : null);

        for (const sessEntry of readdirSync(workDirGroupPath, { withFileTypes: true })) {
          if (!sessEntry.isDirectory() || sessEntry.name.startsWith(".")) continue;
          const sessionDir = join(workDirGroupPath, sessEntry.name);
          const hasContext = existsSync(join(sessionDir, "context.jsonl"));
          const hasWire = Boolean(findSessionWireFile(sessionDir));
          if (hasContext || hasWire) {
            found.push({
              sessionDir,
              workDirKey,
              resolvedWorkDir: mappedWorkDir,
            });
          }
        }
      }
    }

    return found;
  }

  async listSessions(filter?: ListSessionsFilter): Promise<RawHarnessSessionSummary[]> {
    const sessionDirs = this.collectAllSessionDirs(filter?.projectPath);
    const summaries: RawHarnessSessionSummary[] = [];

    for (const item of sessionDirs) {
      const parsed = parseKimiSessionDir(
        item.sessionDir,
        item.workDirKey,
        item.resolvedWorkDir,
      );
      if (parsed.turns.length === 0) {
        continue;
      }
      if (filter?.projectPath && !pathsMatchProject(parsed.cwd, filter.projectPath)) {
        continue;
      }

      summaries.push({
        harness: "kimi",
        conversationId: parsed.sessionId,
        title: parsed.title,
        projectPath: parsed.cwd,
        workspacePaths: parsed.cwd ? [parsed.cwd] : [],
        updatedAt: parsed.lastTimestamp ?? new Date().toISOString(),
        stepCount: parsed.turns.length,
        status: parsed.archived ? "archived" : "idle",
        harnessProjectId: parsed.workDirKey,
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
    const sessionDirs = this.collectAllSessionDirs();
    let matched: ParsedKimiSession | null = null;

    for (const item of sessionDirs) {
      const dirSessionId = resolve(item.sessionDir).split(/[\\/]/).pop();
      if (dirSessionId === conversationId) {
        matched = parseKimiSessionDir(
          item.sessionDir,
          item.workDirKey,
          item.resolvedWorkDir,
          options,
        );
        break;
      }
    }

    if (!matched) {
      throw new Error(`Kimi CLI session "${conversationId}" not found under ${this.sessionsDir}.`);
    }

    const now = new Date().toISOString();
    const metadata: Record<string, unknown> = {
      kimiWorkDirKey: matched.workDirKey,
    };
    if (matched.modelsUsed.length > 0) {
      metadata.modelsUsed = matched.modelsUsed;
    }

    return {
      meta: {
        title: matched.title,
        sourceHarness: "kimi",
        sourceConversationId: matched.sessionId,
        codeCommitSha: null,
        codeBranch: null,
        tags: ["kimi"],
        metadata,
        createdAt: matched.firstTimestamp ?? now,
        updatedAt: matched.lastTimestamp ?? now,
      },
      projectPath: matched.cwd,
      turns: matched.turns,
      artifacts: [],
      contextMarkdown: synthesizeKimiContext(matched),
    };
  }

  async restoreSession(
    snapshot: HistoricalSessionSnapshot,
    options: RestoreSessionOptions,
  ): Promise<RestoreSessionResult> {
    const handoffBundle = materializeHandoffBundle(options.paths, snapshot, {
      outDir: options.outDir,
      targetHarness: "kimi",
    });

    const targetCwd = canonicalizePath(options.targetProjectPath ?? process.cwd());
    const requestedMode = options.mode ?? "auto";

    if (requestedMode === "handoff" || options.dryRun) {
      const launchCommand = `cd ${JSON.stringify(targetCwd)} && kimi --work-dir ${JSON.stringify(targetCwd)} --prompt "Read ${handoffBundle.handoffPath} and continue the restored session."`;
      return {
        harness: "kimi",
        mode: "handoff",
        handoffBundle,
        launchCommand,
        instructions: `Materialized Kimi CLI handoff at ${handoffBundle.handoffPath}\nContinue with: ${launchCommand}`,
      };
    }

    const canReuseId =
      snapshot.meta.sourceHarness === "kimi" &&
      typeof snapshot.meta.sourceConversationId === "string" &&
      SAFE_KIMI_SESSION_ID_REGEX.test(snapshot.meta.sourceConversationId.trim()) &&
      !snapshot.meta.sourceConversationId.includes("..");
    const sessionId = sanitizeKimiSessionId(
      canReuseId ? snapshot.meta.sourceConversationId!.trim() : randomUUID(),
    );

    const workDirHash = encodeKimiWorkDirHash(targetCwd);
    const targetSessionDir = join(this.sessionsDir, workDirHash, sessionId);
    const targetContextFile = join(targetSessionDir, "context.jsonl");
    const targetWireFile = join(targetSessionDir, "wire.jsonl");

    if ((existsSync(targetContextFile) || existsSync(targetWireFile)) && !options.force) {
      throw new Error(
        `Kimi CLI session already exists at "${targetSessionDir}". Pass --force to overwrite it safely.`,
      );
    }

    const nativePath = writeKimiNativeSession(targetSessionDir, snapshot);
    upsertKimiWorkDirMeta(this.kimiDir, targetCwd, sessionId);

    const launchCommand = `cd ${JSON.stringify(targetCwd)} && kimi --work-dir ${JSON.stringify(targetCwd)} --session ${sessionId}`;
    return {
      harness: "kimi",
      mode: "native",
      conversationId: sessionId,
      nativePath,
      handoffBundle,
      launchCommand,
      instructions: [
        `Wrote native Kimi CLI session (${snapshot.turns.length} turn(s)) to: ${targetSessionDir}`,
        `Resume natively with full replay history: ${launchCommand}`,
      ].join("\n"),
    };
  }
}

export function createKimiAdapter(options?: KimiAdapterOptions): KimiAdapter {
  return new KimiAdapter(options);
}
