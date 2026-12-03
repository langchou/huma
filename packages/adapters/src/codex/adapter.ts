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

export interface CodexAdapterOptions {
  homeDir?: string;
  codexDir?: string;
}

interface CodexRolloutEnvelope {
  timestamp?: string;
  type?: string;
  id?: string;
  cwd?: string;
  payload?: {
    id?: string;
    cwd?: string;
    timestamp?: string;
    type?: string;
    role?: string;
    message?: string;
    model?: string;
    name?: string;
    call_id?: string;
    arguments?: unknown;
    summary?: Array<{ type?: string; text?: string }>;
    content?: string | Array<{ type?: string; text?: string }>;
  };
}

interface ParsedCodexSession {
  sessionId: string;
  filePath: string;
  cwd: string | null;
  title: string;
  turns: AppendTurnInput[];
  firstTimestamp: string | null;
  lastTimestamp: string | null;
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

function normalizeTimestamp(raw: unknown): string | null {
  if (typeof raw !== "string" || raw.trim().length === 0) return null;
  const d = new Date(raw);
  return Number.isNaN(d.getTime()) ? null : d.toISOString();
}

function extractIdFromRolloutFilename(filePath: string): string {
  const base = basename(filePath, ".jsonl");
  const uuidMatch = /([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})$/i.exec(base);
  if (uuidMatch?.[1]) return uuidMatch[1];
  return base.replace(/^rollout-/, "");
}

function extractCodexContentText(
  content: string | Array<{ type?: string; text?: string }> | undefined,
): string {
  if (typeof content === "string") return content.trim();
  if (!Array.isArray(content)) return "";
  return content
    .map((block) => (block && typeof block.text === "string" ? block.text : ""))
    .filter((s) => s.trim().length > 0)
    .join("\n\n")
    .trim();
}

function deriveTitle(firstUserText: string | null, sessionId: string): string {
  if (firstUserText) {
    const firstLine = firstUserText.split(/\r?\n/)[0]?.trim() ?? "";
    if (firstLine.length > 0) {
      return firstLine.length > 72 ? `${firstLine.slice(0, 71)}…` : firstLine;
    }
  }
  return `Codex Session ${sessionId.slice(0, 8)}`;
}

export function parseCodexRolloutFile(
  filePath: string,
  _options?: ExportSessionOptions,
): ParsedCodexSession {
  const rawText = readFileSync(filePath, "utf-8");
  const lines = rawText.split(/\r?\n/);

  let sessionId = extractIdFromRolloutFilename(filePath);
  let cwd: string | null = null;
  let firstTimestamp: string | null = null;
  let lastTimestamp: string | null = null;
  let pendingThinking: string | null = null;

  const responseTurns: AppendTurnInput[] = [];
  const eventTurns: AppendTurnInput[] = [];

  for (const line of lines) {
    const trimmed = line.trim();
    if (!trimmed) continue;

    let entry: CodexRolloutEnvelope;
    try {
      entry = JSON.parse(trimmed) as CodexRolloutEnvelope;
    } catch {
      continue;
    }

    const ts = normalizeTimestamp(entry.timestamp ?? entry.payload?.timestamp);
    if (ts) {
      if (!firstTimestamp) firstTimestamp = ts;
      lastTimestamp = ts;
    }

    if (entry.type === "session_meta" && entry.payload) {
      if (typeof entry.payload.id === "string" && entry.payload.id.trim()) {
        sessionId = entry.payload.id.trim();
      }
      if (typeof entry.payload.cwd === "string" && entry.payload.cwd.trim()) {
        cwd = entry.payload.cwd.trim();
      }
      continue;
    }

    // Legacy top-level meta line without envelope
    if (!entry.type && typeof entry.id === "string") {
      sessionId = entry.id;
      if (typeof entry.cwd === "string" && entry.cwd.trim()) {
        cwd = entry.cwd.trim();
      }
      continue;
    }

    if (entry.type === "response_item" && entry.payload) {
      const p = entry.payload;
      if (p.type === "reasoning" && Array.isArray(p.summary)) {
        const text = p.summary
          .map((s) => (typeof s.text === "string" ? s.text : ""))
          .filter(Boolean)
          .join("\n")
          .trim();
        if (text) pendingThinking = text;
        continue;
      }

      if (p.type === "function_call" && typeof p.name === "string" && p.name) {
        let parsedArgs: unknown = p.arguments;
        if (typeof p.arguments === "string") {
          try {
            parsedArgs = JSON.parse(p.arguments);
          } catch {
            parsedArgs = p.arguments;
          }
        }
        const toolCall: ToolCall = {
          id: typeof p.call_id === "string" ? p.call_id : undefined,
          name: p.name,
          arguments: parsedArgs,
        };
        responseTurns.push({
          sequence: responseTurns.length + 1,
          role: "assistant",
          type: "tool_call",
          sourceHarness: "codex",
          createdAt: ts ?? new Date().toISOString(),
          model: typeof p.model === "string" ? p.model : null,
          content: `[Tool call: ${p.name}]`,
          thinking: pendingThinking,
          toolCalls: [toolCall],
        });
        pendingThinking = null;
        continue;
      }

      if (p.type === "message" && (p.role === "user" || p.role === "assistant")) {
        const text = extractCodexContentText(p.content);
        if (!text) continue;
        responseTurns.push({
          sequence: responseTurns.length + 1,
          role: p.role,
          type: "message",
          sourceHarness: "codex",
          createdAt: ts ?? new Date().toISOString(),
          model: typeof p.model === "string" ? p.model : null,
          content: text,
          thinking: p.role === "assistant" ? pendingThinking : null,
        });
        if (p.role === "assistant") pendingThinking = null;
        continue;
      }
    }

    if (entry.type === "event_msg" && entry.payload) {
      const p = entry.payload;
      if (p.type === "user_message" && typeof p.message === "string" && p.message.trim()) {
        eventTurns.push({
          sequence: eventTurns.length + 1,
          role: "user",
          type: "message",
          sourceHarness: "codex",
          createdAt: ts ?? new Date().toISOString(),
          content: p.message.trim(),
        });
      } else if (
        (p.type === "agent_message" || p.type === "agent_response") &&
        typeof p.message === "string" &&
        p.message.trim()
      ) {
        eventTurns.push({
          sequence: eventTurns.length + 1,
          role: "assistant",
          type: "message",
          sourceHarness: "codex",
          createdAt: ts ?? new Date().toISOString(),
          content: p.message.trim(),
        });
      }
    }
  }

  // Prefer structured `response_item` turns; fall back to `event_msg` turns if none present
  const turns = responseTurns.length > 0 ? responseTurns : eventTurns;
  const firstUser = turns.find((t) => t.role === "user")?.content ?? null;

  return {
    sessionId,
    filePath,
    cwd,
    title: deriveTitle(firstUser, sessionId),
    turns,
    firstTimestamp,
    lastTimestamp,
  };
}

function synthesizeCodexContext(parsed: ParsedCodexSession): string {
  const lines: string[] = [
    `# ${parsed.title}`,
    "",
    `- **Source Harness**: \`codex\``,
    `- **Session ID**: \`${parsed.sessionId}\``,
  ];
  if (parsed.cwd) {
    lines.push(`- **Workspace**: \`${parsed.cwd}\``);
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

function formatRolloutTimestampForFilename(iso: string): string {
  // "2026-12-01T14:55:00.000Z" -> "2026-12-01T14-55-00"
  return iso.slice(0, 19).replace(/:/g, "-");
}

function writeCodexNativeRollout(
  targetFile: string,
  sessionId: string,
  targetCwd: string,
  snapshot: HistoricalSessionSnapshot,
): void {
  const createdAt = snapshot.meta.createdAt || new Date().toISOString();
  const lines: string[] = [];

  lines.push(
    JSON.stringify({
      timestamp: createdAt,
      type: "session_meta",
      payload: {
        id: sessionId,
        timestamp: createdAt,
        cwd: targetCwd,
        originator: "huma",
        cli_version: "0.2.7",
        source: "cli",
      },
    }),
  );

  for (const turn of snapshot.turns) {
    if (turn.role !== "user" && turn.role !== "assistant") {
      continue;
    }

    if (turn.role === "assistant" && turn.thinking) {
      lines.push(
        JSON.stringify({
          timestamp: turn.createdAt,
          type: "response_item",
          payload: {
            type: "reasoning",
            summary: [{ type: "summary_text", text: turn.thinking }],
          },
        }),
      );
    }

    lines.push(
      JSON.stringify({
        timestamp: turn.createdAt,
        type: "response_item",
        payload: {
          type: "message",
          role: turn.role,
          content: [
            {
              type: turn.role === "user" ? "input_text" : "output_text",
              text: turn.content,
            },
          ],
        },
      }),
    );

    lines.push(
      JSON.stringify({
        timestamp: turn.createdAt,
        type: "event_msg",
        payload: {
          type: turn.role === "user" ? "user_message" : "agent_message",
          message: turn.content,
        },
      }),
    );
  }

  mkdirSync(dirname(targetFile), { recursive: true });
  const tmpPath = `${targetFile}.huma-tmp-${process.pid}`;
  writeFileSync(tmpPath, `${lines.join("\n")}\n`, "utf-8");
  renameSync(tmpPath, targetFile);
}

export class CodexAdapter implements HarnessAdapter {
  readonly id = "codex" as const;
  readonly displayName = "Codex CLI";

  readonly codexDir: string;
  readonly sessionsDir: string;

  constructor(options?: CodexAdapterOptions) {
    const baseHome = options?.homeDir ?? homedir();
    this.codexDir = options?.codexDir ?? join(baseHome, ".codex");
    this.sessionsDir = join(this.codexDir, "sessions");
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
    if (existsSync(this.codexDir)) {
      return {
        harness: this.id,
        displayName: this.displayName,
        detected: true,
        dataDir: this.codexDir,
      };
    }
    return {
      harness: this.id,
      displayName: this.displayName,
      detected: false,
      dataDir: null,
    };
  }

  private findAllRolloutFiles(): string[] {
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
    const files = this.findAllRolloutFiles();
    const summaries: RawHarnessSessionSummary[] = [];

    for (const filePath of files) {
      const parsed = parseCodexRolloutFile(filePath);
      if (parsed.turns.length === 0) continue;
      if (filter?.projectPath && !pathsMatchProject(parsed.cwd, filter.projectPath)) {
        continue;
      }

      const mtimeIso = statSync(filePath).mtime.toISOString();
      summaries.push({
        harness: "codex",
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
    const files = this.findAllRolloutFiles();
    let matched: ParsedCodexSession | null = null;
    for (const filePath of files) {
      const parsed = parseCodexRolloutFile(filePath, options);
      if (parsed.sessionId === conversationId) {
        matched = parsed;
        break;
      }
    }

    if (!matched) {
      throw new Error(`Codex CLI session "${conversationId}" not found under ${this.sessionsDir}.`);
    }

    const now = new Date().toISOString();
    return {
      meta: {
        title: matched.title,
        sourceHarness: "codex",
        sourceConversationId: matched.sessionId,
        codeCommitSha: null,
        codeBranch: null,
        tags: ["codex"],
        createdAt: matched.firstTimestamp ?? now,
        updatedAt: matched.lastTimestamp ?? statSync(matched.filePath).mtime.toISOString(),
      },
      projectPath: matched.cwd,
      turns: matched.turns,
      artifacts: [],
      contextMarkdown: synthesizeCodexContext(matched),
    };
  }

  async restoreSession(
    snapshot: HistoricalSessionSnapshot,
    options: RestoreSessionOptions,
  ): Promise<RestoreSessionResult> {
    const handoffBundle = materializeHandoffBundle(options.paths, snapshot, {
      outDir: options.outDir,
      targetHarness: "codex",
    });

    const targetCwd = resolve(options.targetProjectPath ?? process.cwd());
    const requestedMode = options.mode ?? "auto";

    if (requestedMode === "handoff" || options.dryRun) {
      const launchCommand = `cd ${JSON.stringify(targetCwd)} && codex "Read ${handoffBundle.handoffPath} and continue the restored session."`;
      return {
        harness: "codex",
        mode: "handoff",
        handoffBundle,
        launchCommand,
        instructions: `Materialized Codex handoff at ${handoffBundle.handoffPath}\nContinue with: ${launchCommand}`,
      };
    }

    const reuseId =
      snapshot.meta.sourceHarness === "codex" &&
      snapshot.meta.sourceConversationId &&
      UUID_REGEX.test(snapshot.meta.sourceConversationId);
    const sessionId = reuseId ? snapshot.meta.sourceConversationId! : randomUUID();

    // Check if an existing rollout file already exists for this session ID
    const existingFile = this.findAllRolloutFiles().find((f) => f.includes(sessionId));
    if (existingFile && !options.force) {
      throw new Error(
        `Codex CLI rollout file already exists for session "${sessionId}" at "${existingFile}". Pass --force to overwrite it.`,
      );
    }

    const stampIso = snapshot.meta.updatedAt || new Date().toISOString();
    const dateObj = new Date(stampIso);
    const year = String(dateObj.getUTCFullYear());
    const month = String(dateObj.getUTCMonth() + 1).padStart(2, "0");
    const day = String(dateObj.getUTCDate()).padStart(2, "0");
    const targetFile =
      existingFile ??
      join(
        this.sessionsDir,
        year,
        month,
        day,
        `rollout-${formatRolloutTimestampForFilename(stampIso)}-${sessionId}.jsonl`,
      );

    writeCodexNativeRollout(targetFile, sessionId, targetCwd, snapshot);

    const launchCommand = `cd ${JSON.stringify(targetCwd)} && codex resume ${sessionId}`;
    return {
      harness: "codex",
      mode: "native",
      conversationId: sessionId,
      nativePath: targetFile,
      handoffBundle,
      launchCommand,
      instructions: [
        `Wrote native Codex CLI rollout (${snapshot.turns.length} turn(s)) to: ${targetFile}`,
        `Resume natively with full scrollable history: ${launchCommand}`,
      ].join("\n"),
    };
  }
}

export function createCodexAdapter(options?: CodexAdapterOptions): CodexAdapter {
  return new CodexAdapter(options);
}
