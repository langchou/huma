import { existsSync, readdirSync, realpathSync, statSync } from "node:fs";
import { homedir } from "node:os";
import { basename, join, resolve } from "node:path";
import type { HistoricalSessionSnapshot } from "@huma/core";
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
  env?: Record<string, string | undefined>;
  fetchImpl?: typeof fetch;
}

function canonicalizePath(p: string): string {
  const abs = resolve(p);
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
  private readonly env?: Record<string, string | undefined>;
  private readonly fetchImpl?: typeof fetch;

  constructor(options?: AntigravityAdapterOptions) {
    const baseHome = options?.homeDir ?? homedir();
    this.antigravityDir = options?.antigravityDir ?? join(baseHome, ".gemini", "antigravity");
    this.brainDir = join(this.antigravityDir, "brain");
    this.env = options?.env;
    this.fetchImpl = options?.fetchImpl;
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
    if (existsSync(this.antigravityDir)) {
      return {
        harness: this.id,
        displayName: this.displayName,
        detected: true,
        dataDir: this.antigravityDir,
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
    const dbRows = readAntigravitySummaries(this.antigravityDir);
    const dbMap = new Map<string, AntigravitySummaryRow>();
    for (const row of dbRows) {
      dbMap.set(row.conversationId, row);
    }

    const brainDirs = listBrainConversationDirs(this.antigravityDir);
    const brainMap = new Map<string, (typeof brainDirs)[number]>();
    for (const b of brainDirs) {
      brainMap.set(b.conversationId, b);
    }

    const conversationsDir = join(this.antigravityDir, "conversations");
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
    const brainConvDir = join(this.brainDir, conversationId);
    const convDbPath = join(this.antigravityDir, "conversations", `${conversationId}.db`);
    const convPbPath = join(this.antigravityDir, "conversations", `${conversationId}.pb`);
    const dbRows = readAntigravitySummaries(this.antigravityDir);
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
      this.antigravityDir,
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
