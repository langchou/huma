import { existsSync, readFileSync } from "node:fs";
import { basename, join, resolve } from "node:path";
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

interface ParsedDroidSession {
  sessionId: string;
  cwd: string | null;
  title: string;
  turns: AppendTurnInput[];
  modelsUsed: string[];
  firstTimestamp: string;
  lastTimestamp: string;
}

function parseDroidSessionFile(
  filePath: string,
  options?: ExportSessionOptions,
): ParsedDroidSession | null {
  let rawText: string;
  try {
    rawText = readFileSync(filePath, "utf-8");
  } catch {
    return null;
  }

  let sessionId = basename(filePath, ".jsonl");
  let cwd: string | null = null;
  let explicitTitle: string | null = null;
  let settingsModel: string | null = null;
  let metaCreated: string | null = null;

  const settingsPath = filePath.replace(/\.jsonl$/, ".settings.json");
  if (existsSync(settingsPath)) {
    try {
      const settings = JSON.parse(readFileSync(settingsPath, "utf-8")) as Record<string, unknown>;
      if (typeof settings.model === "string" && settings.model.trim()) {
        settingsModel = settings.model.trim();
      }
      if (typeof settings.sessionTitle === "string" && settings.sessionTitle.trim()) {
        explicitTitle = settings.sessionTitle.trim();
      } else if (typeof settings.title === "string" && settings.title.trim()) {
        explicitTitle = settings.title.trim();
      }
      if (typeof settings.cwd === "string" && settings.cwd.trim()) {
        cwd = settings.cwd.trim();
      } else if (typeof settings.workingDirectory === "string" && settings.workingDirectory.trim()) {
        cwd = settings.workingDirectory.trim();
      }
    } catch {
      // ignore invalid settings.json
    }
  }

  const records: Array<Record<string, unknown>> = [];
  for (const line of rawText.split(/\r?\n/)) {
    const trimmed = line.trim();
    if (!trimmed) continue;
    try {
      const entry = JSON.parse(trimmed) as Record<string, unknown>;
      if (entry.type === "session_start" || entry.type === "session") {
        if (typeof entry.id === "string" && entry.id.trim()) sessionId = entry.id.trim();
        if (!cwd && typeof entry.cwd === "string" && entry.cwd.trim()) cwd = entry.cwd.trim();
        if (!explicitTitle && typeof entry.sessionTitle === "string" && entry.sessionTitle.trim()) {
          explicitTitle = entry.sessionTitle.trim();
        } else if (!explicitTitle && typeof entry.title === "string" && entry.title.trim()) {
          explicitTitle = entry.title.trim();
        }
        const ts = normalizeTimestamp(entry.timestamp ?? entry.createdAt);
        if (ts && !metaCreated) metaCreated = ts;
        continue;
      }
      if (!cwd && typeof entry.cwd === "string" && entry.cwd.trim()) {
        cwd = entry.cwd.trim();
      }
      if (entry.type === "title" && typeof entry.title === "string" && entry.title.trim()) {
        explicitTitle = entry.title.trim();
        continue;
      }
      records.push(entry);
    } catch {
      // ignore malformed JSONL line
    }
  }

  const built = buildTurnsFromGenericRecords("droid", records, options);
  const modelsUsed = Array.from(
    new Set([...built.modelsUsed, ...(settingsModel ? [settingsModel] : [])]),
  ).sort();
  const mtimeIso = safeStatMtimeIso(filePath);

  return {
    sessionId,
    cwd,
    title: deriveSessionTitle([explicitTitle, built.firstUserText], "Droid", sessionId),
    turns: built.turns,
    modelsUsed,
    firstTimestamp: metaCreated ?? built.firstTimestamp ?? mtimeIso,
    lastTimestamp: built.lastTimestamp ?? mtimeIso,
  };
}

export function createDroidAdapter(options?: AdapterRuntimeOptions): HarnessAdapter {
  const ctx = resolveAdapterEnv(options);
  const factoryDir = ctx.env.FACTORY_HOME_OVERRIDE?.trim()
    ? join(resolve(ctx.env.FACTORY_HOME_OVERRIDE.trim()), ".factory")
    : join(ctx.homeDir, ".factory");
  const sessionsDir = join(factoryDir, "sessions");

  const findFiles = (): string[] =>
    walkFiles(sessionsDir, (_abs, name) => name.endsWith(".jsonl"), 5);

  return {
    id: "droid",
    displayName: "Droid",

    async detect(): Promise<HarnessDetectionResult> {
      if (existsSync(sessionsDir)) {
        return { harness: "droid", displayName: "Droid", detected: true, dataDir: sessionsDir };
      }
      const bin = findBinary("droid", ctx);
      if (bin) {
        return {
          harness: "droid",
          displayName: "Droid",
          detected: true,
          dataDir: existsSync(factoryDir) ? factoryDir : bin,
        };
      }
      return { harness: "droid", displayName: "Droid", detected: false, dataDir: null };
    },

    async listSessions(filter?: ListSessionsFilter): Promise<RawHarnessSessionSummary[]> {
      const summaries: RawHarnessSessionSummary[] = [];
      for (const filePath of findFiles()) {
        const parsed = parseDroidSessionFile(filePath);
        if (!parsed || parsed.turns.length === 0) continue;
        if (filter?.projectPath && !pathsMatchProject(parsed.cwd, filter.projectPath)) continue;
        summaries.push({
          harness: "droid",
          conversationId: parsed.sessionId,
          title: parsed.title,
          projectPath: parsed.cwd,
          workspacePaths: parsed.cwd ? [parsed.cwd] : [],
          updatedAt: parsed.lastTimestamp,
          stepCount: parsed.turns.length,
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
      let matched: ParsedDroidSession | null = null;
      for (const filePath of findFiles()) {
        const parsed = parseDroidSessionFile(filePath, exportOpts);
        if (
          parsed &&
          (parsed.sessionId === conversationId || basename(filePath, ".jsonl") === conversationId)
        ) {
          matched = parsed;
          break;
        }
      }
      if (!matched) {
        throw new Error(`Droid session "${conversationId}" not found under ${sessionsDir}.`);
      }
      return {
        meta: {
          title: matched.title,
          sourceHarness: "droid",
          sourceConversationId: matched.sessionId,
          codeCommitSha: null,
          codeBranch: null,
          tags: ["droid"],
          metadata: matched.modelsUsed.length > 0 ? { modelsUsed: matched.modelsUsed } : undefined,
          createdAt: matched.firstTimestamp,
          updatedAt: matched.lastTimestamp,
        },
        projectPath: matched.cwd,
        turns: matched.turns,
        artifacts: [],
        contextMarkdown: synthesizeMarkdownContext({
          harness: "droid",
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
        harness: "droid",
        displayName: "Droid",
        snapshot,
        options: restoreOpts,
        cliCommand: "droid",
      });
    },
  };
}
