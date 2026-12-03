import { randomUUID } from "node:crypto";
import {
  existsSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  realpathSync,
  renameSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { homedir } from "node:os";
import { basename, dirname, join, posix, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import {
  type AppendTurnInput,
  type HistoricalSessionSnapshot,
  isMacOsTccProtectedPath,
  materializeHandoffBundle,
  sha256Hex,
  type Turn,
} from "@huma/core";
import { collectAntigravityArtifacts } from "../antigravity/artifacts.ts";
import {
  ANTIGRAVITY_NATIVE_ANNOTATIONS_KEY,
  ANTIGRAVITY_NATIVE_DB_KEY,
  ANTIGRAVITY_NATIVE_PB_KEY,
  ANTIGRAVITY_NATIVE_RAW_SUMMARY_KEY,
  ANTIGRAVITY_NATIVE_SUMMARY_KEY,
  ANTIGRAVITY_NATIVE_TRANSCRIPT_FULL_KEY,
  ANTIGRAVITY_NATIVE_TRANSCRIPT_KEY,
  backupFileWithSidecars,
  buildFinalRawSummaryBytes,
  CLI_SUMMARIES_PROTO_FILENAME,
  isValidSqliteBytes,
  preparePatchedConversationDbBytes,
  removeSqliteSidecars,
  sqliteDbContentEquals,
  trySnapshotSqliteConversationDb,
  upsertConversationSummaryRow,
  upsertSummariesStateProtoFile,
} from "../antigravity/native-mirror.ts";
import {
  type AntigravitySummaryRow,
  listBrainConversationDirs,
  readAntigravitySummaries,
  readConversationRawSummaryBlob,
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
export const AGY_CLI_NATIVE_RAW_SUMMARY_KEY = `${AGY_CLI_NATIVE_PREFIX}/raw_summary.pb`;
export const AGY_CLI_NATIVE_ANNOTATIONS_KEY = `${AGY_CLI_NATIVE_PREFIX}/annotations.pbtxt`;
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
  if (isMacOsTccProtectedPath(abs)) {
    return abs;
  }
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

/**
 * Reads `conversation_summaries.db` without mutating the source directory.
 * Supports both legacy 12-column and modern 21-column Antigravity 2.36 schemas.
 */
export function readAgyCliSummaries(agyCliDir: string): AntigravitySummaryRow[] {
  return readAntigravitySummaries(agyCliDir);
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

function updateConversationMetadataCache(
  agyCliDir: string,
  conversationId: string,
  lastModifiedTimeIso: string,
): void {
  const metaPath = join(agyCliDir, "cache", "conversation_metadata.json");
  let parsed: AgyCliMetadataFile = {};
  if (existsSync(metaPath)) {
    try {
      const raw = JSON.parse(readFileSync(metaPath, "utf-8")) as unknown;
      if (raw && typeof raw === "object" && !Array.isArray(raw)) {
        parsed = raw as AgyCliMetadataFile;
      }
    } catch {
      parsed = {};
    }
  }
  const conversations =
    parsed.conversations && typeof parsed.conversations === "object"
      ? { ...parsed.conversations }
      : {};
  conversations[conversationId] = {
    is_internal: false,
    last_modified_time: lastModifiedTimeIso,
  };
  writeFileAtomic(
    metaPath,
    `${JSON.stringify({ ...parsed, conversations }, null, 2)}\n`,
  );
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

  const rawSummaryBytes = readConversationRawSummaryBlob(agyCliDir, safeId);
  if (rawSummaryBytes && rawSummaryBytes.byteLength > 0) {
    mirrorArtifacts.push({
      relativeName: AGY_CLI_NATIVE_RAW_SUMMARY_KEY,
      content: rawSummaryBytes,
      mimeType: "application/x-protobuf",
    });
  }

  const annotationsPath = join(agyCliDir, "annotations", `${safeId}.pbtxt`);
  if (existsSync(annotationsPath) && statSync(annotationsPath).isFile()) {
    mirrorArtifacts.push({
      relativeName: AGY_CLI_NATIVE_ANNOTATIONS_KEY,
      content: new Uint8Array(readFileSync(annotationsPath)),
      mimeType: "text/plain",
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
      const hasNativeStore = convFileIds.has(convId);

      // Skip Desktop Antigravity rows mirrored into CLI summaries DB without local CLI files
      if (dbRow?.appDataDir === "antigravity" && !brainInfo && !hasNativeStore) {
        continue;
      }

      if (!filter?.includeSubagents) {
        if (
          (dbRow && (dbRow.nestingDepth > 0 || dbRow.parentConversationId.trim().length > 0)) ||
          metaEntry?.isInternal
        ) {
          continue;
        }
      }

      const hasTranscript = Boolean(brainInfo?.transcriptPath);
      if (!hasTranscript && !hasNativeStore && (!dbRow || dbRow.stepCount === 0)) {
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
        hasNativeStore,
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

    const rawSummaryArtifact =
      snapshot.artifacts.find((a) => a.relativeName === AGY_CLI_NATIVE_RAW_SUMMARY_KEY) ??
      snapshot.artifacts.find((a) => a.relativeName === ANTIGRAVITY_NATIVE_RAW_SUMMARY_KEY);
    const annotationsArtifact =
      snapshot.artifacts.find((a) => a.relativeName === AGY_CLI_NATIVE_ANNOTATIONS_KEY) ??
      snapshot.artifacts.find((a) => a.relativeName === ANTIGRAVITY_NATIVE_ANNOTATIONS_KEY);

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

    const targetWorkspaceUris = [pathToFileURL(targetCwd).toString()];
    const workspaceUris = JSON.stringify(targetWorkspaceUris);
    const resolvedProjectId = options.projectId?.trim() || "default-cli-project";

    // Patch conversations/<id>.db `trajectory_metadata_blob` for Machine B before collision guard & write
    let finalConvBytes = nativeArtifact?.content ?? null;
    let trajectoryId = conversationId;
    let stepCountFromDb: number | null = null;
    let patchedTrajectoryMetadata: Uint8Array | null = null;

    if (finalConvBytes && nativeKind === "db") {
      const prepared = preparePatchedConversationDbBytes(finalConvBytes, {
        conversationId,
        workspaceUris: targetWorkspaceUris,
        projectId: resolvedProjectId,
        createdAtIso: snapshot.meta.createdAt,
      });
      finalConvBytes = prepared.dbBytes;
      if (prepared.trajectoryId) {
        trajectoryId = prepared.trajectoryId;
      }
      stepCountFromDb = prepared.stepCountFromDb;
      patchedTrajectoryMetadata = prepared.patchedTrajectoryMetadata;
    }

    const targetConvPath = join(this.conversationsDir, `${conversationId}.${nativeKind}`);
    const brainConvDir = join(this.brainDir, conversationId);
    const logsDir = join(brainConvDir, ".system_generated", "logs");
    const transcriptPath = join(logsDir, "transcript.jsonl");

    if (finalConvBytes) {
      if (existsSync(targetConvPath) && !options.force) {
        const matchesExisting =
          nativeKind === "db"
            ? sqliteDbContentEquals(targetConvPath, finalConvBytes)
            : bytesEqual(new Uint8Array(readFileSync(targetConvPath)), finalConvBytes);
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
    const convBackupPath = finalConvBytes
      ? backupFileWithSidecars(
          this.agyCliDir,
          targetConvPath,
          `conversation-${conversationId}`,
          `.${nativeKind}`,
        )
      : undefined;
    const backupPath = summariesBackupPath ?? convBackupPath;

    if (finalConvBytes) {
      writeFileAtomic(targetConvPath, finalConvBytes);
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

    const resolvedTitle = savedSummary?.title || snapshot.meta.title;
    const annotationsTargetPath = join(this.agyCliDir, "annotations", `${conversationId}.pbtxt`);
    if (annotationsArtifact?.content && annotationsArtifact.content.byteLength > 0) {
      writeFileAtomic(annotationsTargetPath, annotationsArtifact.content);
    } else if (!existsSync(annotationsTargetPath) && resolvedTitle.trim().length > 0) {
      writeFileAtomic(annotationsTargetPath, `title:${JSON.stringify(resolvedTitle.trim())}\n`);
    }

    const firstUserTurn = snapshot.turns.find((t) => t.role === "user");
    const preview =
      savedSummary?.preview ||
      (firstUserTurn ? firstUserTurn.content.replace(/\s+/g, " ").trim().slice(0, 140) : "");
    const resolvedStepCount =
      savedSummary?.stepCount ?? stepCountFromDb ?? snapshot.turns.length;
    const resolvedLastModIso = savedSummary?.lastModifiedTime ?? snapshot.meta.updatedAt;
    const resolvedLastUserInputIso = savedSummary?.lastUserInputTime ?? resolvedLastModIso;
    const resolvedLastUserInputStepIdx = savedSummary?.lastUserInputStepIndex ?? -1;

    const finalRawSummary = buildFinalRawSummaryBytes({
      capturedRawSummaryBytes: rawSummaryArtifact?.content ?? null,
      title: resolvedTitle,
      stepCount: resolvedStepCount,
      trajectoryId,
      cascadeId: conversationId,
      createdAtIso: snapshot.meta.createdAt,
      lastModifiedIso: resolvedLastModIso,
      lastUserInputIso: resolvedLastUserInputIso,
      lastUserInputStepIndex: resolvedLastUserInputStepIdx,
      status: savedSummary?.status || "CASCADE_RUN_STATUS_IDLE",
      workspaceUris: targetWorkspaceUris,
      projectId: resolvedProjectId,
      patchedTrajectoryMetadata,
    });

    const protoResult = upsertSummariesStateProtoFile(this.agyCliDir, {
      filename: CLI_SUMMARIES_PROTO_FILENAME,
      conversationId,
      rawSummary: finalRawSummary,
      includeModTimeMap: false,
    });

    upsertConversationSummaryRow(summariesDbPath, {
      conversationId,
      title: resolvedTitle,
      preview,
      stepCount: resolvedStepCount,
      lastModifiedTime: resolvedLastModIso,
      lastUserInputTime: resolvedLastUserInputIso,
      lastUserInputStepIndex: resolvedLastUserInputStepIdx,
      workspaceUris,
      status: "CASCADE_RUN_STATUS_IDLE",
      source: "",
      projectId: resolvedProjectId,
      agentName: savedSummary?.agentName ?? "",
      parentConversationId: savedSummary?.parentConversationId ?? "",
      nestingDepth: savedSummary?.nestingDepth ?? 0,
      appDataDir: "antigravity-cli",
      rawSummary: finalRawSummary,
      groupId: savedSummary?.groupId ?? "",
    });

    updateLastConversationsCache(this.agyCliDir, targetCwd, conversationId);
    updateConversationMetadataCache(this.agyCliDir, conversationId, resolvedLastModIso);

    const hasNativeMirror = Boolean(finalConvBytes);
    const launchCommand = hasNativeMirror
      ? buildAgyCliResumeCommand(conversationId, targetCwd)
      : promptLaunch;
    const nativePath = hasNativeMirror ? targetConvPath : transcriptPath;

    return {
      harness: "agy-cli",
      mode: "native",
      conversationId,
      nativePath,
      backupPath: backupPath ?? protoResult.backupPath,
      handoffBundle,
      launchCommand,
      instructions: [
        `Restored Antigravity CLI session "${resolvedTitle}" (${conversationId}) to ${this.agyCliDir}`,
        `  Native Path: ${nativePath}`,
        `  Index Proto: ${protoResult.protoPath}`,
        ...(summariesBackupPath ? [`  DB Backup:   ${summariesBackupPath}`] : []),
        ...(protoResult.backupPath ? [`  PB Backup:   ${protoResult.backupPath}`] : []),
        ...(convBackupPath ? [`  Conv Backup: ${convBackupPath}`] : []),
        `  Resume CLI:  ${launchCommand}`,
      ].join("\n"),
    };
  }
}

export function createAgyCliAdapter(options?: AgyCliAdapterOptions): AgyCliAdapter {
  return new AgyCliAdapter(options);
}
