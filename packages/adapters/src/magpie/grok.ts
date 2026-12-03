import { existsSync, readdirSync, readFileSync } from "node:fs";
import { basename, join, resolve } from "node:path";
import type { AppendTurnInput, HistoricalSessionSnapshot } from "@huma/core";
import { buildTurnsFromGenericRecords } from "../shared/message-parser.ts";
import {
  type AdapterRuntimeOptions,
  createHandoffRestore,
  deriveSessionTitle,
  normalizeTimestamp,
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

interface ParsedGrokSession {
  sessionId: string;
  cwd: string | null;
  title: string;
  turns: AppendTurnInput[];
  modelsUsed: string[];
  firstTimestamp: string;
  lastTimestamp: string;
}

function decodeUrlEncodedCwd(rawDirName: string): string | null {
  try {
    const decoded = decodeURIComponent(rawDirName);
    if (decoded.startsWith("/") || /^[A-Za-z]:[\\/]/.test(decoded)) {
      return decoded;
    }
  } catch {
    // ignore invalid percent-encoding
  }
  return null;
}

function readJsonlRecords(filePath: string): Array<Record<string, unknown>> {
  if (!existsSync(filePath)) return [];
  const records: Array<Record<string, unknown>> = [];
  try {
    const raw = readFileSync(filePath, "utf-8");
    for (const line of raw.split(/\r?\n/)) {
      const trimmed = line.trim();
      if (!trimmed) continue;
      try {
        const obj = JSON.parse(trimmed);
        if (obj && typeof obj === "object" && !Array.isArray(obj)) {
          records.push(obj as Record<string, unknown>);
        }
      } catch {
        // ignore malformed line
      }
    }
  } catch {
    // ignore read error
  }
  return records;
}

function parseGrokSessionDir(
  sessionDir: string,
  encodedCwdDirName: string,
  options?: ExportSessionOptions,
): ParsedGrokSession | null {
  const fallbackId = basename(sessionDir);
  const summaryPath = join(sessionDir, "summary.json");
  const chatHistoryPath = join(sessionDir, "chat_history.jsonl");
  const updatesPath = join(sessionDir, "updates.jsonl");

  if (!existsSync(summaryPath) && !existsSync(chatHistoryPath) && !existsSync(updatesPath)) {
    return null;
  }

  let sessionId = fallbackId;
  let cwd: string | null = decodeUrlEncodedCwd(encodedCwdDirName);
  let explicitTitle: string | null = null;
  let metaModel: string | null = null;
  let metaCreated: string | null = null;
  let metaUpdated: string | null = null;

  if (existsSync(summaryPath)) {
    try {
      const sum = JSON.parse(readFileSync(summaryPath, "utf-8")) as Record<string, unknown>;
      if (typeof sum.id === "string" && sum.id.trim()) sessionId = sum.id.trim();
      else if (typeof sum.session_id === "string" && sum.session_id.trim()) {
        sessionId = sum.session_id.trim();
      }
      if (typeof sum.title === "string" && sum.title.trim()) explicitTitle = sum.title.trim();
      else if (typeof sum.summary === "string" && sum.summary.trim()) {
        explicitTitle = sum.summary.trim();
      }
      if (typeof sum.cwd === "string" && sum.cwd.trim()) cwd = sum.cwd.trim();
      else if (typeof sum.working_dir === "string" && sum.working_dir.trim()) {
        cwd = sum.working_dir.trim();
      } else if (typeof sum.workspace === "string" && sum.workspace.trim()) {
        cwd = sum.workspace.trim();
      }
      if (typeof sum.model === "string" && sum.model.trim()) metaModel = sum.model.trim();
      metaCreated = normalizeTimestamp(sum.created_at ?? sum.createdAt);
      metaUpdated = normalizeTimestamp(sum.updated_at ?? sum.updatedAt);
    } catch {
      // ignore invalid summary.json
    }
  }

  const chatRecords = readJsonlRecords(chatHistoryPath);
  const updateRecords = readJsonlRecords(updatesPath);
  for (const upd of updateRecords) {
    if (!explicitTitle && typeof upd.title === "string" && upd.title.trim()) {
      explicitTitle = upd.title.trim();
    }
    if (!cwd && typeof upd.cwd === "string" && upd.cwd.trim()) {
      cwd = upd.cwd.trim();
    }
  }

  const primaryBuilt = buildTurnsFromGenericRecords("grok", chatRecords, options);
  const built =
    primaryBuilt.turns.length > 0
      ? primaryBuilt
      : buildTurnsFromGenericRecords("grok", updateRecords, options);

  const modelsUsed = Array.from(
    new Set([...built.modelsUsed, ...(metaModel ? [metaModel] : [])]),
  ).sort();
  const statTarget = existsSync(chatHistoryPath)
    ? chatHistoryPath
    : existsSync(updatesPath)
      ? updatesPath
      : summaryPath;
  const mtimeIso = safeStatMtimeIso(statTarget);

  return {
    sessionId,
    cwd,
    title: deriveSessionTitle([explicitTitle, built.firstUserText], "Grok Build", sessionId),
    turns: built.turns,
    modelsUsed,
    firstTimestamp: metaCreated ?? built.firstTimestamp ?? mtimeIso,
    lastTimestamp: metaUpdated ?? built.lastTimestamp ?? mtimeIso,
  };
}

export function createGrokAdapter(options?: AdapterRuntimeOptions): HarnessAdapter {
  const ctx = resolveAdapterEnv(options);
  const grokHome = ctx.env.GROK_HOME?.trim()
    ? resolve(ctx.env.GROK_HOME.trim())
    : join(ctx.homeDir, ".grok");
  const configPath = join(grokHome, "config.toml");
  const sessionsDir = join(grokHome, "sessions");

  const loadAllSessions = (exportOpts?: ExportSessionOptions): ParsedGrokSession[] => {
    if (!existsSync(sessionsDir)) return [];
    const results: ParsedGrokSession[] = [];
    let cwdEntries;
    try {
      cwdEntries = readdirSync(sessionsDir, { withFileTypes: true });
    } catch {
      return [];
    }
    for (const cwdEntry of cwdEntries) {
      if (!cwdEntry.isDirectory()) continue;
      const cwdDir = join(sessionsDir, cwdEntry.name);
      let sessEntries;
      try {
        sessEntries = readdirSync(cwdDir, { withFileTypes: true });
      } catch {
        continue;
      }
      for (const sessEntry of sessEntries) {
        if (!sessEntry.isDirectory()) continue;
        const parsed = parseGrokSessionDir(
          join(cwdDir, sessEntry.name),
          cwdEntry.name,
          exportOpts,
        );
        if (parsed && parsed.turns.length > 0) {
          results.push(parsed);
        }
      }
    }
    return results;
  };

  return {
    id: "grok",
    displayName: "Grok Build",

    async detect(): Promise<HarnessDetectionResult> {
      if (existsSync(sessionsDir)) {
        return { harness: "grok", displayName: "Grok Build", detected: true, dataDir: sessionsDir };
      }
      if (existsSync(configPath)) {
        return { harness: "grok", displayName: "Grok Build", detected: true, dataDir: grokHome };
      }
      return { harness: "grok", displayName: "Grok Build", detected: false, dataDir: null };
    },

    async listSessions(filter?: ListSessionsFilter): Promise<RawHarnessSessionSummary[]> {
      const sessions = loadAllSessions();
      const summaries: RawHarnessSessionSummary[] = [];

      for (const s of sessions) {
        if (filter?.projectPath && !pathsMatchProject(s.cwd, filter.projectPath)) continue;
        summaries.push({
          harness: "grok",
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
        throw new Error(`Grok Build session "${conversationId}" not found under ${sessionsDir}.`);
      }
      return {
        meta: {
          title: matched.title,
          sourceHarness: "grok",
          sourceConversationId: matched.sessionId,
          codeCommitSha: null,
          codeBranch: null,
          tags: ["grok"],
          metadata: matched.modelsUsed.length > 0 ? { modelsUsed: matched.modelsUsed } : undefined,
          createdAt: matched.firstTimestamp,
          updatedAt: matched.lastTimestamp,
        },
        projectPath: matched.cwd,
        turns: matched.turns,
        artifacts: [],
        contextMarkdown: synthesizeMarkdownContext({
          harness: "grok",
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
        harness: "grok",
        displayName: "Grok Build",
        snapshot,
        options: restoreOpts,
        cliCommand: "grok",
      });
    },
  };
}
