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

export interface ClaudeCodeAdapterOptions {
  homeDir?: string;
  claudeDir?: string;
}

interface RawClaudeBlock {
  type?: string;
  text?: string;
  thinking?: string;
  id?: string;
  name?: string;
  input?: unknown;
  content?: unknown;
  is_error?: boolean;
}

interface RawClaudeEntry {
  uuid?: string;
  parentUuid?: string | null;
  sessionId?: string;
  isSidechain?: boolean;
  cwd?: string;
  timestamp?: string;
  type?: string;
  summary?: string;
  message?: {
    role?: string;
    model?: string;
    content?: string | RawClaudeBlock[];
    usage?: {
      input_tokens?: number;
      output_tokens?: number;
      cache_read_input_tokens?: number;
    };
  };
}

interface ParsedClaudeSession {
  sessionId: string;
  filePath: string;
  cwd: string | null;
  title: string;
  turns: AppendTurnInput[];
  modelsUsed: string[];
  firstTimestamp: string | null;
  lastTimestamp: string | null;
  isSidechainFile: boolean;
}

const UUID_REGEX = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

/**
 * Encodes an absolute project path into Claude Code's `~/.claude/projects/<encoded>/` directory name.
 * Replaces path separators (`/`, `\`) and drive colons (`:`) with `-`.
 */
export function encodeClaudeProjectPath(absPath: string): string {
  return resolve(absPath).replace(/[\\/:]/g, "-");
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
  if (typeof raw !== "string" || raw.trim().length === 0) return null;
  const d = new Date(raw);
  return Number.isNaN(d.getTime()) ? null : d.toISOString();
}

function extractTextFromUnknown(val: unknown): string {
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
      .filter(Boolean)
      .join("\n");
  }
  return "";
}

function deriveTitle(
  explicitSummary: string | null,
  firstUserText: string | null,
  sessionId: string,
): string {
  if (explicitSummary && explicitSummary.trim().length > 0) {
    return explicitSummary.trim();
  }
  if (firstUserText) {
    const firstLine = firstUserText.split(/\r?\n/)[0]?.trim() ?? "";
    if (firstLine.length > 0) {
      return firstLine.length > 72 ? `${firstLine.slice(0, 71)}…` : firstLine;
    }
  }
  return `Claude Code Session ${sessionId.slice(0, 8)}`;
}

export function parseClaudeSessionFile(
  filePath: string,
  options?: ExportSessionOptions,
): ParsedClaudeSession {
  const filenameBase = basename(filePath, ".jsonl");
  const isSidechainFile = filenameBase.startsWith("agent-");
  const rawText = readFileSync(filePath, "utf-8");
  const lines = rawText.split(/\r?\n/);

  let sessionId = filenameBase;
  let cwd: string | null = null;
  let explicitSummary: string | null = null;
  let firstUserText: string | null = null;
  let firstTimestamp: string | null = null;
  let lastTimestamp: string | null = null;
  const modelsSet = new Set<string>();
  const turns: AppendTurnInput[] = [];
  let seq = 0;

  for (const line of lines) {
    const trimmed = line.trim();
    if (!trimmed) continue;

    let entry: RawClaudeEntry;
    try {
      entry = JSON.parse(trimmed) as RawClaudeEntry;
    } catch {
      continue;
    }

    if (typeof entry.sessionId === "string" && entry.sessionId.trim().length > 0) {
      sessionId = entry.sessionId.trim();
    }
    if (!cwd && typeof entry.cwd === "string" && entry.cwd.trim().length > 0) {
      cwd = entry.cwd.trim();
    }
    if (entry.type === "summary" && typeof entry.summary === "string" && entry.summary.trim()) {
      explicitSummary = entry.summary.trim();
      continue;
    }

    if (entry.isSidechain && !options?.includeSystemMessages) {
      continue;
    }

    const ts = normalizeTimestamp(entry.timestamp);
    if (ts) {
      if (!firstTimestamp) firstTimestamp = ts;
      lastTimestamp = ts;
    }

    const entryType = entry.type ?? entry.message?.role;
    if (entryType !== "user" && entryType !== "assistant") {
      continue;
    }

    const msg = entry.message;
    if (!msg) continue;

    let textParts: string[] = [];
    let thinkingParts: string[] = [];
    const toolCalls: ToolCall[] = [];
    let hasToolResultsOnly = false;

    if (typeof msg.content === "string") {
      if (msg.content.trim().length > 0) {
        textParts.push(msg.content);
      }
    } else if (Array.isArray(msg.content)) {
      let sawToolResult = false;
      for (const block of msg.content) {
        if (!block || typeof block !== "object") continue;
        if (block.type === "text" && typeof block.text === "string" && block.text.trim()) {
          textParts.push(block.text);
        } else if (
          block.type === "thinking" &&
          typeof block.thinking === "string" &&
          block.thinking.trim()
        ) {
          thinkingParts.push(block.thinking);
        } else if (block.type === "tool_use" && typeof block.name === "string" && block.name) {
          toolCalls.push({
            id: typeof block.id === "string" ? block.id : undefined,
            name: block.name,
            arguments: block.input,
          });
        } else if (block.type === "tool_result") {
          sawToolResult = true;
          if (options?.includeToolResults) {
            const outText = extractTextFromUnknown(block.content);
            if (outText.trim()) {
              textParts.push(outText.trim());
            }
          }
        }
      }
      if (sawToolResult && textParts.length === 0 && toolCalls.length === 0 && thinkingParts.length === 0) {
        hasToolResultsOnly = true;
      }
    }

    if (hasToolResultsOnly && !options?.includeToolResults) {
      continue;
    }

    const content = textParts.join("\n\n").trim();
    const thinking = thinkingParts.length > 0 ? thinkingParts.join("\n\n") : null;
    if (!content && !thinking && toolCalls.length === 0) {
      continue;
    }

    if (entryType === "user" && !firstUserText && content.length > 0) {
      firstUserText = content;
    }

    const model = typeof msg.model === "string" && msg.model.trim() ? msg.model.trim() : null;
    if (model) {
      modelsSet.add(model);
    }

    let usage: TokenUsage | undefined;
    if (msg.usage) {
      const inputTokens =
        typeof msg.usage.input_tokens === "number" ? msg.usage.input_tokens : undefined;
      const outputTokens =
        typeof msg.usage.output_tokens === "number" ? msg.usage.output_tokens : undefined;
      const cacheReadTokens =
        typeof msg.usage.cache_read_input_tokens === "number"
          ? msg.usage.cache_read_input_tokens
          : undefined;
      if (inputTokens !== undefined || outputTokens !== undefined || cacheReadTokens !== undefined) {
        usage = {
          inputTokens,
          outputTokens,
          cacheReadTokens,
          totalTokens: (inputTokens ?? 0) + (outputTokens ?? 0),
        };
      }
    }

    seq += 1;
    const isToolOnly = !content && toolCalls.length > 0;
    turns.push({
      sequence: seq,
      role: entryType === "user" ? "user" : "assistant",
      type: isToolOnly ? "tool_call" : "message",
      sourceHarness: "claude-code",
      createdAt: ts ?? new Date().toISOString(),
      model,
      content: content || `[Tool calls: ${toolCalls.map((t) => t.name).join(", ")}]`,
      thinking,
      toolCalls: toolCalls.length > 0 ? toolCalls : undefined,
      usage,
    });
  }

  return {
    sessionId,
    filePath,
    cwd,
    title: deriveTitle(explicitSummary, firstUserText, sessionId),
    turns,
    modelsUsed: Array.from(modelsSet).sort(),
    firstTimestamp,
    lastTimestamp,
    isSidechainFile,
  };
}

function synthesizeClaudeContext(parsed: ParsedClaudeSession): string {
  const lines: string[] = [
    `# ${parsed.title}`,
    "",
    `- **Source Harness**: \`claude-code\``,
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

export function writeClaudeNativeJsonl(
  targetFile: string,
  sessionId: string,
  targetCwd: string,
  snapshot: HistoricalSessionSnapshot,
): void {
  const lines: string[] = [];
  let prevUuid: string | null = null;

  for (const turn of snapshot.turns) {
    if (turn.role !== "user" && turn.role !== "assistant") {
      continue;
    }

    const entryUuid = randomUUID();
    const isAssistant = turn.role === "assistant";

    let content: string | RawClaudeBlock[];
    if (isAssistant && (turn.thinking || (turn.toolCalls && turn.toolCalls.length > 0))) {
      const blocks: RawClaudeBlock[] = [];
      if (turn.thinking) {
        blocks.push({ type: "thinking", thinking: turn.thinking });
      }
      if (turn.content.trim().length > 0) {
        blocks.push({ type: "text", text: turn.content });
      }
      content = blocks.length > 0 ? blocks : [{ type: "text", text: turn.content }];
    } else if (isAssistant) {
      content = [{ type: "text", text: turn.content }];
    } else {
      content = turn.content;
    }

    const record: Record<string, unknown> = {
      parentUuid: prevUuid,
      isSidechain: false,
      userType: "external",
      cwd: targetCwd,
      sessionId,
      version: "2.0.0",
      type: turn.role,
      uuid: entryUuid,
      timestamp: turn.createdAt,
      message: {
        role: turn.role,
        content,
        ...(isAssistant && turn.model ? { model: turn.model } : {}),
      },
    };

    lines.push(JSON.stringify(record));
    prevUuid = entryUuid;
  }

  mkdirSync(dirname(targetFile), { recursive: true });
  const tmpPath = `${targetFile}.huma-tmp-${process.pid}`;
  writeFileSync(tmpPath, `${lines.join("\n")}\n`, "utf-8");
  renameSync(tmpPath, targetFile);
}

export class ClaudeCodeAdapter implements HarnessAdapter {
  readonly id = "claude-code" as const;
  readonly displayName = "Claude Code";

  readonly claudeDir: string;
  readonly projectsDir: string;

  constructor(options?: ClaudeCodeAdapterOptions) {
    const baseHome = options?.homeDir ?? homedir();
    this.claudeDir = options?.claudeDir ?? join(baseHome, ".claude");
    this.projectsDir = join(this.claudeDir, "projects");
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
    if (existsSync(this.claudeDir)) {
      return {
        harness: this.id,
        displayName: this.displayName,
        detected: true,
        dataDir: this.claudeDir,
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
    if (!existsSync(this.projectsDir)) return [];
    const files: string[] = [];
    for (const projEntry of readdirSync(this.projectsDir, { withFileTypes: true })) {
      if (!projEntry.isDirectory()) continue;
      const projDir = join(this.projectsDir, projEntry.name);
      for (const fileEntry of readdirSync(projDir, { withFileTypes: true })) {
        if (fileEntry.isFile() && fileEntry.name.endsWith(".jsonl")) {
          files.push(join(projDir, fileEntry.name));
        }
      }
    }
    return files;
  }

  async listSessions(filter?: ListSessionsFilter): Promise<RawHarnessSessionSummary[]> {
    const files = this.findAllSessionFiles();
    const summaries: RawHarnessSessionSummary[] = [];

    for (const filePath of files) {
      const parsed = parseClaudeSessionFile(filePath);
      if (parsed.isSidechainFile && !filter?.includeSubagents) {
        continue;
      }
      if (parsed.turns.length === 0) {
        continue;
      }
      if (filter?.projectPath && !pathsMatchProject(parsed.cwd, filter.projectPath)) {
        continue;
      }

      const mtimeIso = statSync(filePath).mtime.toISOString();
      summaries.push({
        harness: "claude-code",
        conversationId: parsed.sessionId,
        title: parsed.title,
        projectPath: parsed.cwd,
        workspacePaths: parsed.cwd ? [parsed.cwd] : [],
        updatedAt: parsed.lastTimestamp ?? mtimeIso,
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
    let matched: ParsedClaudeSession | null = null;
    for (const filePath of files) {
      const parsed = parseClaudeSessionFile(filePath, options);
      if (parsed.sessionId === conversationId || basename(filePath, ".jsonl") === conversationId) {
        matched = parsed;
        break;
      }
    }

    if (!matched) {
      throw new Error(`Claude Code session "${conversationId}" not found under ${this.projectsDir}.`);
    }

    const now = new Date().toISOString();
    return {
      meta: {
        title: matched.title,
        sourceHarness: "claude-code",
        sourceConversationId: matched.sessionId,
        codeCommitSha: null,
        codeBranch: null,
        tags: ["claude-code"],
        metadata:
          matched.modelsUsed.length > 0 ? { modelsUsed: matched.modelsUsed } : undefined,
        createdAt: matched.firstTimestamp ?? now,
        updatedAt: matched.lastTimestamp ?? statSync(matched.filePath).mtime.toISOString(),
      },
      projectPath: matched.cwd,
      turns: matched.turns,
      artifacts: [],
      contextMarkdown: synthesizeClaudeContext(matched),
    };
  }

  async restoreSession(
    snapshot: HistoricalSessionSnapshot,
    options: RestoreSessionOptions,
  ): Promise<RestoreSessionResult> {
    const handoffBundle = materializeHandoffBundle(options.paths, snapshot, {
      outDir: options.outDir,
      targetHarness: "claude-code",
    });

    const targetCwd = resolve(options.targetProjectPath ?? process.cwd());
    const requestedMode = options.mode ?? "auto";

    if (requestedMode === "handoff" || options.dryRun) {
      const launchCommand = `cd ${JSON.stringify(targetCwd)} && claude "Read ${handoffBundle.handoffPath} and continue the restored session."`;
      return {
        harness: "claude-code",
        mode: "handoff",
        handoffBundle,
        launchCommand,
        instructions: `Materialized Claude Code handoff at ${handoffBundle.handoffPath}\nContinue with: ${launchCommand}`,
      };
    }

    const reuseId =
      snapshot.meta.sourceHarness === "claude-code" &&
      snapshot.meta.sourceConversationId &&
      UUID_REGEX.test(snapshot.meta.sourceConversationId);
    const sessionId = reuseId ? snapshot.meta.sourceConversationId! : randomUUID();

    const encodedDir = join(this.projectsDir, encodeClaudeProjectPath(targetCwd));
    const targetFile = join(encodedDir, `${sessionId}.jsonl`);

    if (existsSync(targetFile) && !options.force) {
      throw new Error(
        `Claude Code session file already exists at "${targetFile}". Pass --force to overwrite it safely.`,
      );
    }

    writeClaudeNativeJsonl(targetFile, sessionId, targetCwd, snapshot);

    const launchCommand = `cd ${JSON.stringify(targetCwd)} && claude --resume ${sessionId}`;
    return {
      harness: "claude-code",
      mode: "native",
      conversationId: sessionId,
      nativePath: targetFile,
      handoffBundle,
      launchCommand,
      instructions: [
        `Wrote native Claude Code transcript (${snapshot.turns.length} turn(s)) to: ${targetFile}`,
        `Resume natively with full scrollable history: ${launchCommand}`,
      ].join("\n"),
    };
  }
}

export function createClaudeCodeAdapter(options?: ClaudeCodeAdapterOptions): ClaudeCodeAdapter {
  return new ClaudeCodeAdapter(options);
}
