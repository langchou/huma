import { existsSync, readdirSync, readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import type { AppendTurnInput, HistoricalSessionSnapshot } from "@huma/core";
import { buildTurnsFromGenericRecords } from "../shared/message-parser.ts";
import {
  type AdapterRuntimeOptions,
  createHandoffRestore,
  deriveSessionTitle,
  findBinary,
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

interface ParsedClineSession {
  sessionId: string;
  cwd: string | null;
  title: string;
  turns: AppendTurnInput[];
  modelsUsed: string[];
  firstTimestamp: string;
  lastTimestamp: string;
}

function parseClineSessionDir(
  sessionDir: string,
  dirId: string,
  options?: ExportSessionOptions,
): ParsedClineSession | null {
  let entries;
  try {
    entries = readdirSync(sessionDir, { withFileTypes: true });
  } catch {
    return null;
  }

  let sessionId = dirId;
  let cwd: string | null = null;
  let explicitTitle: string | null = null;
  let metaModel: string | null = null;
  let metaCreated: string | null = null;
  let metaUpdated: string | null = null;

  const metaPath = join(sessionDir, `${dirId}.json`);
  if (existsSync(metaPath)) {
    try {
      const meta = JSON.parse(readFileSync(metaPath, "utf-8")) as Record<string, unknown>;
      if (typeof meta.id === "string" && meta.id.trim()) sessionId = meta.id.trim();
      else if (typeof meta.sessionId === "string" && meta.sessionId.trim()) {
        sessionId = meta.sessionId.trim();
      }
      if (typeof meta.title === "string" && meta.title.trim()) explicitTitle = meta.title.trim();
      else if (typeof meta.task === "string" && meta.task.trim()) explicitTitle = meta.task.trim();
      else if (typeof meta.name === "string" && meta.name.trim()) explicitTitle = meta.name.trim();
      if (typeof meta.cwd === "string" && meta.cwd.trim()) cwd = meta.cwd.trim();
      else if (typeof meta.workspacePath === "string" && meta.workspacePath.trim()) {
        cwd = meta.workspacePath.trim();
      } else if (typeof meta.workingDirectory === "string" && meta.workingDirectory.trim()) {
        cwd = meta.workingDirectory.trim();
      }
      if (typeof meta.model === "string" && meta.model.trim()) metaModel = meta.model.trim();
      metaCreated = normalizeTimestamp(meta.createdAt ?? meta.created_at ?? meta.ts);
      metaUpdated = normalizeTimestamp(meta.updatedAt ?? meta.updated_at);
    } catch {
      // ignore invalid meta file
    }
  }

  // Prefer `<id>.messages.json`, then any `*.messages.json`, then `api_conversation_history.json`
  const messageFiles = entries
    .filter((e) => e.isFile() && (e.name.endsWith(".messages.json") || e.name === "api_conversation_history.json"))
    .map((e) => e.name)
    .sort((a, b) => {
      if (a === `${dirId}.messages.json`) return -1;
      if (b === `${dirId}.messages.json`) return 1;
      return a.localeCompare(b);
    });

  const records: Array<Record<string, unknown>> = [];
  let primaryMsgFile: string | null = null;
  for (const name of messageFiles) {
    const filePath = join(sessionDir, name);
    try {
      const parsed = JSON.parse(readFileSync(filePath, "utf-8"));
      const arr = Array.isArray(parsed)
        ? parsed
        : parsed && typeof parsed === "object" && Array.isArray((parsed as Record<string, unknown>).messages)
          ? ((parsed as Record<string, unknown>).messages as unknown[])
          : [];
      for (const item of arr) {
        if (item && typeof item === "object") {
          records.push(item as Record<string, unknown>);
        }
      }
      if (records.length > 0) {
        primaryMsgFile = filePath;
        break;
      }
    } catch {
      // try next messages file
    }
  }

  const built = buildTurnsFromGenericRecords("cline", records, options);
  const modelsUsed = Array.from(
    new Set([...built.modelsUsed, ...(metaModel ? [metaModel] : [])]),
  ).sort();
  const mtimeIso = safeStatMtimeIso(primaryMsgFile ?? (existsSync(metaPath) ? metaPath : sessionDir));

  return {
    sessionId,
    cwd,
    title: deriveSessionTitle([explicitTitle, built.firstUserText], "Cline", sessionId),
    turns: built.turns,
    modelsUsed,
    firstTimestamp: metaCreated ?? built.firstTimestamp ?? mtimeIso,
    lastTimestamp: metaUpdated ?? built.lastTimestamp ?? mtimeIso,
  };
}

export function createClineAdapter(options?: AdapterRuntimeOptions): HarnessAdapter {
  const ctx = resolveAdapterEnv(options);
  const clineDir = ctx.env.CLINE_DIR?.trim()
    ? resolve(ctx.env.CLINE_DIR.trim())
    : join(ctx.homeDir, ".cline");
  const dataDir = join(clineDir, "data");
  const sessionsDir = ctx.env.CLINE_SESSION_DATA_DIR?.trim()
    ? resolve(ctx.env.CLINE_SESSION_DATA_DIR.trim())
    : join(dataDir, "sessions");

  const loadAllSessions = (exportOpts?: ExportSessionOptions): ParsedClineSession[] => {
    if (!existsSync(sessionsDir)) return [];
    const results: ParsedClineSession[] = [];
    let entries;
    try {
      entries = readdirSync(sessionsDir, { withFileTypes: true });
    } catch {
      return [];
    }
    for (const entry of entries) {
      if (!entry.isDirectory()) continue;
      const parsed = parseClineSessionDir(join(sessionsDir, entry.name), entry.name, exportOpts);
      if (parsed && parsed.turns.length > 0) {
        results.push(parsed);
      }
    }
    return results;
  };

  return {
    id: "cline",
    displayName: "Cline",

    async detect(): Promise<HarnessDetectionResult> {
      if (existsSync(sessionsDir)) {
        return { harness: "cline", displayName: "Cline", detected: true, dataDir: sessionsDir };
      }
      if (existsSync(dataDir)) {
        return { harness: "cline", displayName: "Cline", detected: true, dataDir };
      }
      const bin = findBinary("cline", ctx);
      if (bin) {
        return { harness: "cline", displayName: "Cline", detected: true, dataDir: bin };
      }
      return { harness: "cline", displayName: "Cline", detected: false, dataDir: null };
    },

    async listSessions(filter?: ListSessionsFilter): Promise<RawHarnessSessionSummary[]> {
      const sessions = loadAllSessions();
      const summaries: RawHarnessSessionSummary[] = [];

      for (const s of sessions) {
        if (filter?.projectPath && !pathsMatchProject(s.cwd, filter.projectPath)) continue;
        summaries.push({
          harness: "cline",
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
        throw new Error(`Cline session "${conversationId}" not found under ${sessionsDir}.`);
      }
      return {
        meta: {
          title: matched.title,
          sourceHarness: "cline",
          sourceConversationId: matched.sessionId,
          codeCommitSha: null,
          codeBranch: null,
          tags: ["cline"],
          metadata: matched.modelsUsed.length > 0 ? { modelsUsed: matched.modelsUsed } : undefined,
          createdAt: matched.firstTimestamp,
          updatedAt: matched.lastTimestamp,
        },
        projectPath: matched.cwd,
        turns: matched.turns,
        artifacts: [],
        contextMarkdown: synthesizeMarkdownContext({
          harness: "cline",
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
        harness: "cline",
        displayName: "Cline",
        snapshot,
        options: restoreOpts,
        cliCommand: "cline",
      });
    },
  };
}
