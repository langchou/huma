import { existsSync, readdirSync, readFileSync } from "node:fs";
import { basename, dirname, join } from "node:path";
import {
  type AppendTurnInput,
  type HistoricalSessionSnapshot,
  type TokenUsage,
  type ToolCall,
  type TurnRole,
  type TurnStatus,
} from "@huma/core";
import {
  type AdapterRuntimeOptions,
  createHandoffRestore,
  deriveSessionTitle,
  extractTextFromUnknown,
  findBinary,
  normalizeTimestamp,
  normalizeUsage,
  pathsMatchProject,
  resolveAdapterEnv,
  safeStatMtimeIso,
  synthesizeMarkdownContext,
} from "../shared/utils.ts";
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

export interface GeminiCliAdapterOptions extends AdapterRuntimeOptions {
  geminiDir?: string;
}

interface RawGeminiToolCall {
  id?: string;
  name?: string;
  args?: unknown;
  arguments?: unknown;
  input?: unknown;
  result?: unknown;
  output?: unknown;
  error?: unknown;
  status?: string;
}

interface RawGeminiThought {
  subject?: string;
  description?: string;
  text?: string;
}

interface RawGeminiMessage {
  id?: string;
  timestamp?: string | number;
  type?: string;
  role?: string;
  content?: unknown;
  text?: string;
  thoughts?: string | Array<string | RawGeminiThought>;
  thinking?: string;
  toolCalls?: RawGeminiToolCall[];
  tool_calls?: RawGeminiToolCall[];
  tokens?: Record<string, unknown>;
  usage?: Record<string, unknown>;
  model?: string;
  status?: string;
  error?: string;
}

interface RawGeminiSessionSnapshot {
  sessionId?: string;
  id?: string;
  projectHash?: string;
  projectRoot?: string;
  cwd?: string;
  workspacePath?: string;
  startTime?: string | number;
  lastUpdated?: string | number;
  summary?: string;
  title?: string;
  messages?: RawGeminiMessage[];
}

export interface ParsedGeminiSession {
  sessionId: string;
  filePath: string;
  cwd: string | null;
  title: string;
  turns: AppendTurnInput[];
  modelsUsed: string[];
  firstTimestamp: string | null;
  lastTimestamp: string | null;
}

function isGeminiSessionFilename(name: string): boolean {
  return name.startsWith("session-") && (name.endsWith(".json") || name.endsWith(".jsonl"));
}

function resolveProjectRootNearChatFile(filePath: string): string | null {
  // Expected layout: <geminiDir>/tmp/<project>/chats/session-*.{json,jsonl}
  const chatsDir = dirname(filePath);
  const projectTmpDir = dirname(chatsDir);
  const projectRootFile = join(projectTmpDir, ".project_root");
  if (existsSync(projectRootFile)) {
    try {
      const content = readFileSync(projectRootFile, "utf-8").trim();
      if (content) return content;
    } catch {
      // ignore unreadable .project_root
    }
  }
  return null;
}

function extractGeminiThoughts(raw: RawGeminiMessage): string | null {
  const parts: string[] = [];
  if (typeof raw.thinking === "string" && raw.thinking.trim()) {
    parts.push(raw.thinking.trim());
  }
  if (typeof raw.thoughts === "string" && raw.thoughts.trim()) {
    parts.push(raw.thoughts.trim());
  } else if (Array.isArray(raw.thoughts)) {
    for (const item of raw.thoughts) {
      if (typeof item === "string" && item.trim()) {
        parts.push(item.trim());
      } else if (item && typeof item === "object") {
        const subject = typeof item.subject === "string" ? item.subject.trim() : "";
        const desc =
          typeof item.description === "string"
            ? item.description.trim()
            : typeof item.text === "string"
              ? item.text.trim()
              : "";
        const combined = subject && desc ? `${subject}: ${desc}` : desc || subject;
        if (combined) parts.push(combined);
      }
    }
  }
  return parts.length > 0 ? parts.join("\n\n") : null;
}

function normalizeGeminiToolResult(val: unknown): unknown {
  if (val === undefined || val === null) return undefined;
  if (typeof val === "string") return val;
  if (Array.isArray(val)) {
    const extracted = val
      .map((item) => {
        if (typeof item === "string") return item;
        if (item && typeof item === "object") {
          const rec = item as Record<string, unknown>;
          const fr = rec.functionResponse as Record<string, unknown> | undefined;
          const resp = fr?.response as Record<string, unknown> | undefined;
          if (resp) {
            if (typeof resp.output === "string") return resp.output;
            if (typeof resp.error === "string") return resp.error;
            return JSON.stringify(resp);
          }
          if (typeof rec.text === "string") return rec.text;
        }
        return "";
      })
      .filter(Boolean)
      .join("\n");
    if (extracted) return extracted;
  }
  return val;
}

function mapGeminiRole(rawType: string | undefined, rawRole: string | undefined): TurnRole | null {
  const candidate = (rawRole ?? rawType ?? "").trim().toLowerCase();
  if (candidate === "user" || candidate === "human") return "user";
  if (candidate === "gemini" || candidate === "assistant" || candidate === "model") {
    return "assistant";
  }
  if (candidate === "tool" || candidate === "tool_result") return "tool";
  if (candidate === "system" || candidate === "info" || candidate === "error") return "system";
  return null;
}

function mapGeminiStatus(raw: RawGeminiMessage): TurnStatus {
  const lower = (raw.status ?? raw.type ?? "").toLowerCase();
  if (lower === "error" || lower === "failed" || Boolean(raw.error)) return "error";
  if (lower === "cancelled" || lower === "canceled" || lower === "aborted") return "cancelled";
  return "completed";
}

function extractMessagesFromRecordList(
  messages: RawGeminiMessage[],
  options?: ExportSessionOptions,
): {
  turns: AppendTurnInput[];
  firstUserText: string | null;
  modelsUsed: string[];
  firstTimestamp: string | null;
  lastTimestamp: string | null;
} {
  const turns: AppendTurnInput[] = [];
  const modelsSet = new Set<string>();
  let firstUserText: string | null = null;
  let firstTimestamp: string | null = null;
  let lastTimestamp: string | null = null;
  let seq = 0;

  for (const msg of messages) {
    if (!msg || typeof msg !== "object") continue;
    const role = mapGeminiRole(msg.type, msg.role);
    if (!role) continue;
    if (role === "system" && !options?.includeSystemMessages) continue;
    if (role === "tool" && !options?.includeToolResults) continue;

    const ts = normalizeTimestamp(msg.timestamp);
    if (ts) {
      if (!firstTimestamp) firstTimestamp = ts;
      lastTimestamp = ts;
    }

    const rawText =
      typeof msg.content === "string"
        ? msg.content
        : typeof msg.text === "string"
          ? msg.text
          : extractTextFromUnknown(msg.content);
    const content = rawText.trim();
    const thinking = extractGeminiThoughts(msg);

    const rawCalls = Array.isArray(msg.toolCalls)
      ? msg.toolCalls
      : Array.isArray(msg.tool_calls)
        ? msg.tool_calls
        : [];
    const toolCalls: ToolCall[] = [];
    for (const tc of rawCalls) {
      if (!tc || typeof tc !== "object" || typeof tc.name !== "string" || !tc.name.trim()) {
        continue;
      }
      const errText =
        typeof tc.error === "string" && tc.error.trim()
          ? tc.error.trim()
          : tc.status === "error" && typeof tc.result === "string"
            ? tc.result
            : null;
      toolCalls.push({
        id: typeof tc.id === "string" ? tc.id : undefined,
        name: tc.name.trim(),
        arguments: tc.args ?? tc.arguments ?? tc.input,
        output: normalizeGeminiToolResult(tc.result ?? tc.output),
        error: errText,
      });
    }

    if (!content && !thinking && toolCalls.length === 0) {
      continue;
    }

    if (role === "user" && !firstUserText && content) {
      firstUserText = content;
    }

    const model =
      role === "assistant" && typeof msg.model === "string" && msg.model.trim()
        ? msg.model.trim()
        : null;
    if (model) {
      modelsSet.add(model);
    }

    const usage: TokenUsage | undefined =
      role === "assistant" ? normalizeUsage(msg.tokens ?? msg.usage) : undefined;
    const isToolOnly = !content && toolCalls.length > 0;

    seq += 1;
    turns.push({
      sequence: seq,
      role,
      type: role === "tool" ? "tool_result" : isToolOnly ? "tool_call" : "message",
      sourceHarness: "gemini-cli",
      createdAt: ts ?? new Date().toISOString(),
      model,
      status: mapGeminiStatus(msg),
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
    turns,
    firstUserText,
    modelsUsed: Array.from(modelsSet).sort(),
    firstTimestamp,
    lastTimestamp,
  };
}

export function parseGeminiCliSessionFile(
  filePath: string,
  options?: ExportSessionOptions,
): ParsedGeminiSession {
  const ext = filePath.endsWith(".jsonl") ? ".jsonl" : ".json";
  const baseName = basename(filePath, ext);
  const rawText = readFileSync(filePath, "utf-8").trim();

  let sessionId = baseName.replace(/^session-/, "");
  let cwd: string | null = resolveProjectRootNearChatFile(filePath);
  let explicitTitle: string | null = null;
  let metaStart: string | null = null;
  let metaEnd: string | null = null;
  const rawMessages: RawGeminiMessage[] = [];

  if (ext === ".json") {
    try {
      const parsedSnap = JSON.parse(rawText);
      if (parsedSnap && typeof parsedSnap === "object" && !Array.isArray(parsedSnap)) {
        const snap = parsedSnap as RawGeminiSessionSnapshot;
        if (typeof snap.sessionId === "string" && snap.sessionId.trim()) {
          sessionId = snap.sessionId.trim();
        } else if (typeof snap.id === "string" && snap.id.trim()) {
          sessionId = snap.id.trim();
        }
        if (typeof snap.cwd === "string" && snap.cwd.trim()) {
          cwd = snap.cwd.trim();
        } else if (typeof snap.projectRoot === "string" && snap.projectRoot.trim()) {
          cwd = snap.projectRoot.trim();
        } else if (typeof snap.workspacePath === "string" && snap.workspacePath.trim()) {
          cwd = snap.workspacePath.trim();
        }
        if (typeof snap.summary === "string" && snap.summary.trim()) {
          explicitTitle = snap.summary.trim();
        } else if (typeof snap.title === "string" && snap.title.trim()) {
          explicitTitle = snap.title.trim();
        }
        metaStart = normalizeTimestamp(snap.startTime);
        metaEnd = normalizeTimestamp(snap.lastUpdated);
        if (Array.isArray(snap.messages)) {
          rawMessages.push(...snap.messages);
        }
      }
    } catch {
      // Malformed JSON snapshot yields empty turns
    }
  } else {
    for (const line of rawText.split(/\r?\n/)) {
      const trimmed = line.trim();
      if (!trimmed) continue;
      let parsedLine: unknown;
      try {
        parsedLine = JSON.parse(trimmed);
      } catch {
        continue;
      }
      if (!parsedLine || typeof parsedLine !== "object" || Array.isArray(parsedLine)) {
        continue;
      }
      const rec = parsedLine as Record<string, unknown>;

      if (typeof rec.sessionId === "string" && rec.sessionId.trim()) {
        sessionId = rec.sessionId.trim();
      }
      if (!cwd && typeof rec.cwd === "string" && rec.cwd.trim()) {
        cwd = rec.cwd.trim();
      } else if (!cwd && typeof rec.projectRoot === "string" && rec.projectRoot.trim()) {
        cwd = rec.projectRoot.trim();
      }
      if (typeof rec.summary === "string" && rec.summary.trim()) {
        explicitTitle = rec.summary.trim();
      } else if (typeof rec.title === "string" && rec.title.trim()) {
        explicitTitle = rec.title.trim();
      }
      if (rec.$set && typeof rec.$set === "object") {
        const patch = rec.$set as Record<string, unknown>;
        if (typeof patch.summary === "string" && patch.summary.trim()) {
          explicitTitle = patch.summary.trim();
        }
        if (typeof patch.title === "string" && patch.title.trim()) {
          explicitTitle = patch.title.trim();
        }
        const patchTs = normalizeTimestamp(patch.lastUpdated);
        if (patchTs) metaEnd = patchTs;
        continue;
      }

      const startTs = normalizeTimestamp(rec.startTime);
      if (startTs && !metaStart) metaStart = startTs;
      const updTs = normalizeTimestamp(rec.lastUpdated);
      if (updTs) metaEnd = updTs;

      if (rec.type === "session" || rec.type === "metadata" || rec.type === "header") {
        continue;
      }
      if (rec.message && typeof rec.message === "object") {
        rawMessages.push(rec.message as RawGeminiMessage);
      } else {
        rawMessages.push(rec as RawGeminiMessage);
      }
    }
  }

  const parsed = extractMessagesFromRecordList(rawMessages, options);
  const mtimeIso = safeStatMtimeIso(filePath);

  return {
    sessionId,
    filePath,
    cwd,
    title: deriveSessionTitle([explicitTitle, parsed.firstUserText], "Gemini CLI", sessionId),
    turns: parsed.turns,
    modelsUsed: parsed.modelsUsed,
    firstTimestamp: metaStart ?? parsed.firstTimestamp ?? mtimeIso,
    lastTimestamp: metaEnd ?? parsed.lastTimestamp ?? mtimeIso,
  };
}

export class GeminiCliAdapter implements HarnessAdapter {
  readonly id = "gemini-cli" as const;
  readonly displayName = "Gemini CLI";

  readonly geminiDir: string;
  readonly tmpDir: string;
  private readonly ctx: ReturnType<typeof resolveAdapterEnv>;

  constructor(options?: GeminiCliAdapterOptions) {
    this.ctx = resolveAdapterEnv(options);
    const cliHome = this.ctx.env.GEMINI_CLI_HOME?.trim();
    this.geminiDir =
      options?.geminiDir ??
      (cliHome ? join(cliHome, ".gemini") : join(this.ctx.homeDir, ".gemini"));
    this.tmpDir = join(this.geminiDir, "tmp");
  }

  findAllSessionFiles(): string[] {
    if (!existsSync(this.tmpDir)) return [];
    const files: string[] = [];
    let projectEntries;
    try {
      projectEntries = readdirSync(this.tmpDir, { withFileTypes: true });
    } catch {
      return [];
    }

    for (const projEntry of projectEntries) {
      if (!projEntry.isDirectory()) continue;
      const chatsDir = join(this.tmpDir, projEntry.name, "chats");
      if (!existsSync(chatsDir)) continue;
      let chatEntries;
      try {
        chatEntries = readdirSync(chatsDir, { withFileTypes: true });
      } catch {
        continue;
      }
      for (const chatEntry of chatEntries) {
        if (chatEntry.isFile() && isGeminiSessionFilename(chatEntry.name)) {
          files.push(join(chatsDir, chatEntry.name));
        }
      }
    }
    return files;
  }

  async detect(): Promise<HarnessDetectionResult> {
    const sessionFiles = this.findAllSessionFiles();
    if (sessionFiles.length > 0) {
      return {
        harness: this.id,
        displayName: this.displayName,
        detected: true,
        dataDir: this.tmpDir,
      };
    }

    const binPath = findBinary("gemini", this.ctx);
    if (binPath) {
      return {
        harness: this.id,
        displayName: this.displayName,
        detected: true,
        dataDir: existsSync(this.tmpDir) ? this.tmpDir : existsSync(this.geminiDir) ? this.geminiDir : binPath,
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
    const files = this.findAllSessionFiles();
    const summaries: RawHarnessSessionSummary[] = [];

    for (const filePath of files) {
      const parsed = parseGeminiCliSessionFile(filePath);
      if (parsed.turns.length === 0) continue;
      if (filter?.projectPath && !pathsMatchProject(parsed.cwd, filter.projectPath)) {
        continue;
      }
      summaries.push({
        harness: this.id,
        conversationId: parsed.sessionId,
        title: parsed.title,
        projectPath: parsed.cwd,
        workspacePaths: parsed.cwd ? [parsed.cwd] : [],
        updatedAt: parsed.lastTimestamp ?? safeStatMtimeIso(filePath),
        stepCount: parsed.turns.length,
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
    let matched: ParsedGeminiSession | null = null;
    for (const filePath of files) {
      const parsed = parseGeminiCliSessionFile(filePath, options);
      const baseNoExt = basename(filePath, filePath.endsWith(".jsonl") ? ".jsonl" : ".json");
      if (
        parsed.sessionId === conversationId ||
        baseNoExt === conversationId ||
        baseNoExt === `session-${conversationId}`
      ) {
        matched = parsed;
        break;
      }
    }

    if (!matched) {
      throw new Error(`Gemini CLI session "${conversationId}" not found under ${this.tmpDir}.`);
    }

    const now = new Date().toISOString();
    return {
      meta: {
        title: matched.title,
        sourceHarness: this.id,
        sourceConversationId: matched.sessionId,
        codeCommitSha: null,
        codeBranch: null,
        tags: [this.id],
        metadata: matched.modelsUsed.length > 0 ? { modelsUsed: matched.modelsUsed } : undefined,
        createdAt: matched.firstTimestamp ?? now,
        updatedAt: matched.lastTimestamp ?? safeStatMtimeIso(matched.filePath),
      },
      projectPath: matched.cwd,
      turns: matched.turns,
      artifacts: [],
      contextMarkdown: synthesizeMarkdownContext({
        harness: this.id,
        title: matched.title,
        sessionId: matched.sessionId,
        projectPath: matched.cwd,
        modelsUsed: matched.modelsUsed,
        turns: matched.turns,
      }),
    };
  }

  async restoreSession(
    snapshot: HistoricalSessionSnapshot,
    options: RestoreSessionOptions,
  ): Promise<RestoreSessionResult> {
    return createHandoffRestore({
      harness: this.id,
      displayName: this.displayName,
      snapshot,
      options,
      launchCommandBuilder: (handoffPath, targetCwd) =>
        `cd ${JSON.stringify(targetCwd)} && gemini -i "Read ${handoffPath} and continue the restored session."`,
    });
  }
}

export function createGeminiCliAdapter(options?: GeminiCliAdapterOptions): GeminiCliAdapter {
  return new GeminiCliAdapter(options);
}
