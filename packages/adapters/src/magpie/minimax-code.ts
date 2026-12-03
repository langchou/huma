import { existsSync, readFileSync } from "node:fs";
import { basename, dirname, join, resolve } from "node:path";
import type { AppendTurnInput, HistoricalSessionSnapshot } from "@huma/core";
import { buildTurnsFromGenericRecords } from "../shared/message-parser.ts";
import {
  type AdapterRuntimeOptions,
  createHandoffRestore,
  deriveSessionTitle,
  findBinary,
  findMacApp,
  normalizeTimestamp,
  pathsMatchProject,
  resolveAdapterEnv,
  safeStatMtimeIso,
  synthesizeMarkdownContext,
  walkFiles,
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

interface ParsedMiniMaxSession {
  sessionId: string;
  cwd: string | null;
  title: string;
  turns: AppendTurnInput[];
  modelsUsed: string[];
  firstTimestamp: string;
  lastTimestamp: string;
}

function parseMiniMaxSessionDir(
  sessionDir: string,
  messageFiles: string[],
  options?: ExportSessionOptions,
): ParsedMiniMaxSession | null {
  let sessionId = basename(sessionDir);
  let cwd: string | null = null;
  let explicitTitle: string | null = null;
  let metaCreated: string | null = null;
  let metaUpdated: string | null = null;

  for (const metaName of ["session.json", "meta.json", "metadata.json"]) {
    const metaPath = join(sessionDir, metaName);
    if (!existsSync(metaPath)) continue;
    try {
      const meta = JSON.parse(readFileSync(metaPath, "utf-8")) as Record<string, unknown>;
      if (typeof meta.sessionId === "string" && meta.sessionId.trim()) {
        sessionId = meta.sessionId.trim();
      } else if (typeof meta.id === "string" && meta.id.trim()) {
        sessionId = meta.id.trim();
      }
      if (typeof meta.title === "string" && meta.title.trim()) explicitTitle = meta.title.trim();
      if (typeof meta.cwd === "string" && meta.cwd.trim()) cwd = meta.cwd.trim();
      else if (typeof meta.workspacePath === "string" && meta.workspacePath.trim()) {
        cwd = meta.workspacePath.trim();
      }
      metaCreated = normalizeTimestamp(meta.createdAt ?? meta.created_at);
      metaUpdated = normalizeTimestamp(meta.updatedAt ?? meta.updated_at);
      break;
    } catch {
      // ignore invalid meta
    }
  }

  const records: Array<Record<string, unknown>> = [];
  const sortedFiles = [...messageFiles].sort();
  let latestMtime = "";
  for (const filePath of sortedFiles) {
    const mtime = safeStatMtimeIso(filePath);
    if (mtime > latestMtime) latestMtime = mtime;
    try {
      const raw = readFileSync(filePath, "utf-8");
      for (const line of raw.split(/\r?\n/)) {
        const trimmed = line.trim();
        if (!trimmed) continue;
        try {
          const obj = JSON.parse(trimmed) as Record<string, unknown>;
          if (!cwd && typeof obj.cwd === "string" && obj.cwd.trim()) cwd = obj.cwd.trim();
          if (!explicitTitle && typeof obj.title === "string" && obj.title.trim()) {
            explicitTitle = obj.title.trim();
          }
          records.push(obj);
        } catch {
          // ignore malformed line
        }
      }
    } catch {
      // ignore unreadable file
    }
  }

  const built = buildTurnsFromGenericRecords("minimax-code", records, options);
  const fallbackIso = latestMtime || safeStatMtimeIso(sessionDir);
  return {
    sessionId,
    cwd,
    title: deriveSessionTitle([explicitTitle, built.firstUserText], "MiniMax Code", sessionId),
    turns: built.turns,
    modelsUsed: built.modelsUsed,
    firstTimestamp: metaCreated ?? built.firstTimestamp ?? fallbackIso,
    lastTimestamp: metaUpdated ?? built.lastTimestamp ?? fallbackIso,
  };
}

export function createMiniMaxCodeAdapter(options?: AdapterRuntimeOptions): HarnessAdapter {
  const ctx = resolveAdapterEnv(options);
  const rootDir = ctx.env.MINIMAX_DATA_DIR?.trim()
    ? resolve(ctx.env.MINIMAX_DATA_DIR.trim())
    : join(ctx.homeDir, ".minimax");
  const sessionsDir = join(rootDir, "v2", "sessions");

  const loadAllSessions = (exportOpts?: ExportSessionOptions): ParsedMiniMaxSession[] => {
    if (!existsSync(sessionsDir)) return [];
    const files = walkFiles(
      sessionsDir,
      (_abs, name) => name.startsWith("messages") && name.endsWith(".jsonl"),
      8,
    );
    const byDir = new Map<string, string[]>();
    for (const f of files) {
      const dir = dirname(f);
      const list = byDir.get(dir) ?? [];
      list.push(f);
      byDir.set(dir, list);
    }
    const results: ParsedMiniMaxSession[] = [];
    for (const [dir, group] of byDir.entries()) {
      const parsed = parseMiniMaxSessionDir(dir, group, exportOpts);
      if (parsed && parsed.turns.length > 0) {
        results.push(parsed);
      }
    }
    return results;
  };

  return {
    id: "minimax-code",
    displayName: "MiniMax Code",

    async detect(): Promise<HarnessDetectionResult> {
      if (existsSync(sessionsDir)) {
        return {
          harness: "minimax-code",
          displayName: "MiniMax Code",
          detected: true,
          dataDir: sessionsDir,
        };
      }
      if (existsSync(rootDir)) {
        return {
          harness: "minimax-code",
          displayName: "MiniMax Code",
          detected: true,
          dataDir: rootDir,
        };
      }
      const bin = findBinary("mcode", ctx);
      if (bin) {
        return {
          harness: "minimax-code",
          displayName: "MiniMax Code",
          detected: true,
          dataDir: bin,
        };
      }
      const macApp = findMacApp(["MiniMax Code.app"], ctx);
      if (macApp) {
        return {
          harness: "minimax-code",
          displayName: "MiniMax Code",
          detected: true,
          dataDir: macApp,
        };
      }
      return {
        harness: "minimax-code",
        displayName: "MiniMax Code",
        detected: false,
        dataDir: null,
      };
    },

    async listSessions(filter?: ListSessionsFilter): Promise<RawHarnessSessionSummary[]> {
      const summaries: RawHarnessSessionSummary[] = [];
      for (const s of loadAllSessions()) {
        if (filter?.projectPath && !pathsMatchProject(s.cwd, filter.projectPath)) continue;
        summaries.push({
          harness: "minimax-code",
          conversationId: s.sessionId,
          title: s.title,
          projectPath: s.cwd,
          workspacePaths: s.cwd ? [s.cwd] : [],
          updatedAt: s.lastTimestamp,
          stepCount: s.turns.length,
          hasTranscript: true,
        });
      }
      summaries.sort((a, b) => b.updatedAt.localeCompare(a.updatedAt));
      return filter?.limit && filter.limit > 0 ? summaries.slice(0, filter.limit) : summaries;
    },

    async exportSession(
      conversationId: string,
      exportOpts?: ExportSessionOptions,
    ): Promise<ExportedHarnessSession> {
      const matched = loadAllSessions(exportOpts).find((s) => s.sessionId === conversationId);
      if (!matched) {
        throw new Error(
          `MiniMax Code session "${conversationId}" not found under ${sessionsDir}.`,
        );
      }
      return {
        meta: {
          title: matched.title,
          sourceHarness: "minimax-code",
          sourceConversationId: matched.sessionId,
          codeCommitSha: null,
          codeBranch: null,
          tags: ["minimax-code"],
          metadata: matched.modelsUsed.length > 0 ? { modelsUsed: matched.modelsUsed } : undefined,
          createdAt: matched.firstTimestamp,
          updatedAt: matched.lastTimestamp,
        },
        projectPath: matched.cwd,
        turns: matched.turns,
        artifacts: [],
        contextMarkdown: synthesizeMarkdownContext({
          harness: "minimax-code",
          title: matched.title,
          sessionId: matched.sessionId,
          projectPath: matched.cwd,
          modelsUsed: matched.modelsUsed,
          turns: matched.turns,
        }),
      };
    },

    async restoreSession(
      snapshot: HistoricalSessionSnapshot,
      restoreOpts: RestoreSessionOptions,
    ): Promise<RestoreSessionResult> {
      return createHandoffRestore({
        harness: "minimax-code",
        displayName: "MiniMax Code",
        snapshot,
        options: restoreOpts,
        cliCommand: "mcode",
      });
    },
  };
}
