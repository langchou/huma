import { existsSync, readdirSync, realpathSync, statSync } from "node:fs";
import { homedir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";
import { type HistoricalSessionSnapshot, isMacOsTccProtectedPath } from "@huma/core";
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
import { collectAntigravityArtifacts, synthesizeAntigravityContext } from "./artifacts.ts";
import { collectAntigravityNativeMirror } from "./native-mirror.ts";
import { restoreToAntigravity } from "./restore.ts";
import {
  type AntigravitySummaryRow,
  listBrainConversationDirs,
  readAntigravitySummaries,
} from "./summary-db.ts";
import { parseAntigravityTranscriptFiles } from "./transcript.ts";

export interface AntigravityAdapterOptions {
  homeDir?: string;
  antigravityDir?: string;
  insidersDir?: string;
  env?: Record<string, string | undefined>;
  fetchImpl?: typeof fetch;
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

function deriveFallbackTitle(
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
  return `Antigravity Session ${conversationId.slice(0, 8)}`;
}

export class AntigravityAdapter implements HarnessAdapter {
  readonly id = "antigravity" as const;
  readonly displayName = "Antigravity (Desktop / CLI)";

  readonly antigravityDir: string;
  readonly brainDir: string;
  readonly insidersDir: string;
  readonly insidersBrainDir: string;
  private readonly env?: Record<string, string | undefined>;
  private readonly fetchImpl?: typeof fetch;

  constructor(options?: AntigravityAdapterOptions) {
    const baseHome = options?.homeDir ?? homedir();
    this.antigravityDir = options?.antigravityDir ?? join(baseHome, ".gemini", "antigravity");
    this.brainDir = join(this.antigravityDir, "brain");
    this.insidersDir =
      options?.insidersDir ??
      (options?.antigravityDir
        ? join(dirname(options.antigravityDir), "antigravity-insiders")
        : join(baseHome, ".gemini", "antigravity-insiders"));
    this.insidersBrainDir = join(this.insidersDir, "brain");
    this.env = options?.env;
    this.fetchImpl = options?.fetchImpl;
  }

  private getBaseDirs(): string[] {
    const dirs = [this.antigravityDir];
    if (resolve(this.insidersDir) !== resolve(this.antigravityDir)) {
      dirs.push(this.insidersDir);
    }
    return dirs;
  }

  private isSafeConversationId(conversationId: string): boolean {
    return (
      conversationId.length > 0 &&
      conversationId !== "." &&
      conversationId !== ".." &&
      !conversationId.includes("/") &&
      !conversationId.includes("\\") &&
      !conversationId.includes("..") &&
      !conversationId.includes("\0")
    );
  }

  /**
   * Resolves which Antigravity root directory (`~/.gemini/antigravity` or
   * `~/.gemini/antigravity-insiders`) stores `conversationId`, preferring the
   * channel with the newer `updatedAt` timestamp if present in both.
   */
  resolveConversationBaseDir(conversationId: string): string {
    if (!this.isSafeConversationId(conversationId)) {
      return this.antigravityDir;
    }

    let bestDir: string | null = null;
    let bestTimestampMs = -1;

    for (const baseDir of this.getBaseDirs()) {
      if (!existsSync(baseDir)) continue;
      const brainConvDir = join(baseDir, "brain", conversationId);
      const convDbPath = join(baseDir, "conversations", `${conversationId}.db`);
      const convDbWalPath = `${convDbPath}-wal`;
      const convPbPath = join(baseDir, "conversations", `${conversationId}.pb`);
      const hasFiles = existsSync(brainConvDir) || existsSync(convDbPath) || existsSync(convPbPath);
      const dbRow = readAntigravitySummaries(baseDir).find(
        (r) => r.conversationId === conversationId,
      );
      if (!hasFiles && !dbRow) {
        continue;
      }

      let tsMs = 0;
      if (dbRow?.lastModifiedTime) {
        const parsed = Date.parse(dbRow.lastModifiedTime);
        if (Number.isFinite(parsed)) {
          tsMs = Math.max(tsMs, parsed);
        }
      }
      for (const candidate of [
        brainConvDir,
        join(brainConvDir, "transcript.jsonl"),
        join(brainConvDir, "transcript_full.jsonl"),
        join(brainConvDir, ".system_generated", "logs", "transcript.jsonl"),
        join(brainConvDir, ".system_generated", "logs", "transcript_full.jsonl"),
        convDbPath,
        convDbWalPath,
        convPbPath,
      ]) {
        if (existsSync(candidate)) {
          try {
            tsMs = Math.max(tsMs, statSync(candidate).mtimeMs);
          } catch {
            // ignore stat race
          }
        }
      }

      if (bestDir === null || tsMs > bestTimestampMs) {
        bestDir = baseDir;
        bestTimestampMs = tsMs;
      }
    }

    return bestDir ?? this.antigravityDir;
  }

  async detect(): Promise<HarnessDetectionResult> {
    const candidates = [
      this.brainDir,
      this.antigravityDir,
      this.insidersBrainDir,
      join(this.insidersDir, "conversations"),
      this.insidersDir,
    ];
    for (const candidate of candidates) {
      if (existsSync(candidate)) {
        return {
          harness: this.id,
          displayName: this.displayName,
          detected: true,
          dataDir: candidate,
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

  private collectSummariesFromBaseDir(
    baseDir: string,
    filter?: ListSessionsFilter,
  ): RawHarnessSessionSummary[] {
    const dbRows = readAntigravitySummaries(baseDir);
    const dbMap = new Map<string, AntigravitySummaryRow>();
    for (const row of dbRows) {
      dbMap.set(row.conversationId, row);
    }

    const brainDirs = listBrainConversationDirs(baseDir);
    const brainMap = new Map<string, (typeof brainDirs)[number]>();
    for (const b of brainDirs) {
      brainMap.set(b.conversationId, b);
    }

    const conversationsDir = join(baseDir, "conversations");
    const convFileIds = new Set<string>();
    if (existsSync(conversationsDir)) {
      for (const entry of readdirSync(conversationsDir, { withFileTypes: true })) {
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
      const hasNativeStore = convFileIds.has(convId);

      // Skip CLI conversations mirrored into Desktop's conversation_summaries.db (owned by AgyCliAdapter)
      if (
        dbRow &&
        (dbRow.source === "CORTEX_TRAJECTORY_SOURCE_CLI" ||
          dbRow.appDataDir === "antigravity-cli") &&
        !brainInfo &&
        !hasNativeStore
      ) {
        continue;
      }

      // Skip subagent conversations by default
      if (
        !filter?.includeSubagents &&
        dbRow &&
        (dbRow.nestingDepth > 0 || dbRow.parentConversationId.trim().length > 0)
      ) {
        continue;
      }

      // Must have either a brain transcript, a native .db/.pb store, or non-zero steps in DB
      const hasTranscript = Boolean(brainInfo?.transcriptPath);
      if (!hasTranscript && !hasNativeStore && (!dbRow || dbRow.stepCount === 0)) {
        continue;
      }

      const workspacePaths = dbRow?.workspacePaths ?? [];
      if (filter?.projectPath) {
        if (workspacePaths.length === 0 || !pathsMatchProject(workspacePaths, filter.projectPath)) {
          continue;
        }
      }

      const title =
        dbRow?.title && dbRow.title.trim().length > 0
          ? dbRow.title.trim()
          : `Antigravity Session ${convId.slice(0, 8)}`;

      let convFileMtimeIso: string | null = null;
      if (hasNativeStore && !dbRow && !brainInfo) {
        const convDbPath = join(conversationsDir, `${convId}.db`);
        const convDbWalPath = `${convDbPath}-wal`;
        const convPbPath = join(conversationsDir, `${convId}.pb`);
        let bestMtime: number | null = null;
        for (const candidate of [convDbPath, convDbWalPath, convPbPath]) {
          if (existsSync(candidate)) {
            const m = statSync(candidate).mtimeMs;
            if (bestMtime === null || m > bestMtime) {
              bestMtime = m;
            }
          }
        }
        if (bestMtime !== null) {
          convFileMtimeIso = new Date(bestMtime).toISOString();
        }
      }

      summaries.push({
        harness: "antigravity",
        conversationId: convId,
        title,
        projectPath: workspacePaths[0] ?? null,
        workspacePaths,
        updatedAt:
          dbRow?.lastModifiedTime ??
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

    return summaries;
  }

  async listSessions(filter?: ListSessionsFilter): Promise<RawHarnessSessionSummary[]> {
    const byId = new Map<string, RawHarnessSessionSummary>();
    for (const baseDir of this.getBaseDirs()) {
      if (!existsSync(baseDir)) continue;
      for (const item of this.collectSummariesFromBaseDir(baseDir, filter)) {
        const prev = byId.get(item.conversationId);
        if (!prev || item.updatedAt.localeCompare(prev.updatedAt) > 0) {
          byId.set(item.conversationId, item);
        }
      }
    }

    const summaries = Array.from(byId.values());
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
    if (!this.isSafeConversationId(conversationId)) {
      throw new Error(`Invalid Antigravity conversation ID "${conversationId}".`);
    }
    const baseDir = this.resolveConversationBaseDir(conversationId);
    const brainConvDir = join(baseDir, "brain", conversationId);
    const convDbPath = join(baseDir, "conversations", `${conversationId}.db`);
    const convPbPath = join(baseDir, "conversations", `${conversationId}.pb`);
    const dbRows = readAntigravitySummaries(baseDir);
    const dbRow = dbRows.find((r) => r.conversationId === conversationId);

    if (!existsSync(brainConvDir) && !dbRow && !existsSync(convDbPath) && !existsSync(convPbPath)) {
      throw new Error(`Antigravity conversation "${conversationId}" not found.`);
    }

    const transcript = parseAntigravityTranscriptFiles(brainConvDir, {
      conversationId,
      includeToolResults: options?.includeToolResults,
      includeSystemMessages: options?.includeSystemMessages,
    });

    const userArtifacts = collectAntigravityArtifacts(brainConvDir);
    const nativeMirrorArtifacts = collectAntigravityNativeMirror(
      baseDir,
      conversationId,
      dbRow,
    );
    const artifacts = [...userArtifacts, ...nativeMirrorArtifacts];
    const title = deriveFallbackTitle(dbRow, transcript.firstUserPrompt, conversationId);
    const projectPath = dbRow?.workspacePaths[0] ?? null;

    const contextMarkdown = synthesizeAntigravityContext({
      title,
      conversationId,
      projectPath,
      transcript,
      artifacts: userArtifacts,
    });

    const now = new Date().toISOString();
    const createdAt = transcript.firstTimestamp ?? dbRow?.lastModifiedTime ?? now;
    const updatedAt = dbRow?.lastModifiedTime ?? transcript.lastTimestamp ?? now;

    const metadata: Record<string, unknown> = {};
    if (dbRow?.projectId) {
      metadata.antigravityProjectId = dbRow.projectId;
    }
    if (dbRow?.status) {
      metadata.antigravityStatus = dbRow.status;
    }
    if (transcript.modelsUsed.length > 0) {
      metadata.modelsUsed = transcript.modelsUsed;
    }
    if (resolve(baseDir) === resolve(this.insidersDir)) {
      metadata.antigravityChannel = "insiders";
    }

    return {
      meta: {
        title,
        sourceHarness: "antigravity",
        sourceConversationId: conversationId,
        codeCommitSha: null,
        codeBranch: null,
        tags: ["antigravity"],
        metadata: Object.keys(metadata).length > 0 ? metadata : undefined,
        createdAt,
        updatedAt,
      },
      projectPath,
      turns: transcript.turns,
      artifacts,
      contextMarkdown,
    };
  }

  async restoreSession(
    snapshot: HistoricalSessionSnapshot,
    options: RestoreSessionOptions,
  ): Promise<RestoreSessionResult> {
    return restoreToAntigravity(snapshot, options, {
      antigravityDir: this.antigravityDir,
      env: this.env,
      fetchImpl: this.fetchImpl,
    });
  }
}

export function createAntigravityAdapter(options?: AntigravityAdapterOptions): AntigravityAdapter {
  return new AntigravityAdapter(options);
}
