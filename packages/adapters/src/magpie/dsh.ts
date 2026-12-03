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

interface ParsedDshSession {
  sessionId: string;
  cwd: string | null;
  title: string;
  turns: AppendTurnInput[];
  modelsUsed: string[];
  firstTimestamp: string;
  lastTimestamp: string;
}

function readDshText(filePath: string): string | null {
  try {
    if (filePath.endsWith(".zstd") || filePath.endsWith(".zst")) {
      const zstdFn = (Bun as unknown as { zstdDecompressSync?: (data: Uint8Array) => Uint8Array })
        .zstdDecompressSync;
      if (typeof zstdFn !== "function") return null;
      const raw = readFileSync(filePath);
      const decompressed = zstdFn(new Uint8Array(raw));
      return new TextDecoder().decode(decompressed);
    }
    return readFileSync(filePath, "utf-8");
  } catch {
    return null;
  }
}

function isDshSessionFilename(name: string): boolean {
  return (
    name.startsWith("session") &&
    (name.endsWith(".jsonl") || name.endsWith(".jsonl.zstd") || name.endsWith(".jsonl.zst"))
  );
}

function parseDshSessionFile(
  filePath: string,
  options?: ExportSessionOptions,
): ParsedDshSession | null {
  const rawText = readDshText(filePath);
  if (!rawText) return null;

  let sessionId = basename(dirname(filePath));
  let cwd: string | null = null;
  let explicitTitle: string | null = null;
  let metaCreated: string | null = null;
  const records: Array<Record<string, unknown>> = [];

  for (const line of rawText.split(/\r?\n/)) {
    const trimmed = line.trim();
    if (!trimmed) continue;
    try {
      const entry = JSON.parse(trimmed) as Record<string, unknown>;
      const t = typeof entry.type === "string" ? entry.type.toLowerCase() : "";
      if (t === "session" || t === "meta" || t === "session_start" || t === "header") {
        if (typeof entry.id === "string" && entry.id.trim()) sessionId = entry.id.trim();
        else if (typeof entry.session_id === "string" && entry.session_id.trim()) {
          sessionId = entry.session_id.trim();
        }
        if (!cwd && typeof entry.cwd === "string" && entry.cwd.trim()) cwd = entry.cwd.trim();
        if (!explicitTitle && typeof entry.title === "string" && entry.title.trim()) {
          explicitTitle = entry.title.trim();
        }
        const ts = normalizeTimestamp(entry.timestamp ?? entry.created_at ?? entry.createdAt);
        if (ts && !metaCreated) metaCreated = ts;
        continue;
      }
      if (t === "title" || t === "summary") {
        const val =
          typeof entry.title === "string"
            ? entry.title
            : typeof entry.summary === "string"
              ? entry.summary
              : "";
        if (val.trim()) explicitTitle = val.trim();
        continue;
      }
      if (!cwd && typeof entry.cwd === "string" && entry.cwd.trim()) {
        cwd = entry.cwd.trim();
      }
      records.push(entry);
    } catch {
      // ignore malformed line
    }
  }

  const built = buildTurnsFromGenericRecords("dsh", records, options);
  const mtimeIso = safeStatMtimeIso(filePath);

  return {
    sessionId,
    cwd,
    title: deriveSessionTitle([explicitTitle, built.firstUserText], "DeepSeek Harness", sessionId),
    turns: built.turns,
    modelsUsed: built.modelsUsed,
    firstTimestamp: metaCreated ?? built.firstTimestamp ?? mtimeIso,
    lastTimestamp: built.lastTimestamp ?? mtimeIso,
  };
}

export function createDshAdapter(options?: AdapterRuntimeOptions): HarnessAdapter {
  const ctx = resolveAdapterEnv(options);
  const dshHome = ctx.env.DSH_HOME?.trim()
    ? resolve(ctx.env.DSH_HOME.trim())
    : join(ctx.homeDir, ".dsh");
  const sessionsDir = join(dshHome, "sessions");

  const findFiles = (): string[] =>
    walkFiles(sessionsDir, (_abs, name) => isDshSessionFilename(name), 6);

  return {
    id: "dsh",
    displayName: "DeepSeek Harness",

    async detect(): Promise<HarnessDetectionResult> {
      if (existsSync(sessionsDir)) {
        return {
          harness: "dsh",
          displayName: "DeepSeek Harness",
          detected: true,
          dataDir: sessionsDir,
        };
      }
      if (existsSync(dshHome)) {
        return {
          harness: "dsh",
          displayName: "DeepSeek Harness",
          detected: true,
          dataDir: dshHome,
        };
      }
      const bin = findBinary("dsh", ctx);
      if (bin) {
        return {
          harness: "dsh",
          displayName: "DeepSeek Harness",
          detected: true,
          dataDir: bin,
        };
      }
      const macApp = findMacApp(
        ["DeepSeek Harness.app", "DSH NEXT.app", "DSH Desktop.app"],
        ctx,
      );
      if (macApp) {
        return {
          harness: "dsh",
          displayName: "DeepSeek Harness",
          detected: true,
          dataDir: macApp,
        };
      }
      return {
        harness: "dsh",
        displayName: "DeepSeek Harness",
        detected: false,
        dataDir: null,
      };
    },

    async listSessions(filter?: ListSessionsFilter): Promise<RawHarnessSessionSummary[]> {
      const byId = new Map<string, RawHarnessSessionSummary>();
      for (const filePath of findFiles()) {
        const parsed = parseDshSessionFile(filePath);
        if (!parsed || parsed.turns.length === 0) continue;
        if (filter?.projectPath && !pathsMatchProject(parsed.cwd, filter.projectPath)) continue;

        const summary: RawHarnessSessionSummary = {
          harness: "dsh",
          conversationId: parsed.sessionId,
          title: parsed.title,
          projectPath: parsed.cwd,
          workspacePaths: parsed.cwd ? [parsed.cwd] : [],
          updatedAt: parsed.lastTimestamp,
          stepCount: parsed.turns.length,
          hasTranscript: true,
        };
        const prev = byId.get(summary.conversationId);
        if (!prev || summary.updatedAt.localeCompare(prev.updatedAt) > 0) {
          byId.set(summary.conversationId, summary);
        }
      }

      const summaries = Array.from(byId.values());
      summaries.sort((a, b) => b.updatedAt.localeCompare(a.updatedAt));
      return filter?.limit && filter.limit > 0 ? summaries.slice(0, filter.limit) : summaries;
    },

    async exportSession(
      conversationId: string,
      exportOpts?: ExportSessionOptions,
    ): Promise<ExportedHarnessSession> {
      let matched: ParsedDshSession | null = null;
      for (const filePath of findFiles()) {
        const parsed = parseDshSessionFile(filePath, exportOpts);
        if (parsed && parsed.sessionId === conversationId) {
          matched = parsed;
          break;
        }
      }
      if (!matched) {
        throw new Error(`DeepSeek Harness session "${conversationId}" not found under ${sessionsDir}.`);
      }
      return {
        meta: {
          title: matched.title,
          sourceHarness: "dsh",
          sourceConversationId: matched.sessionId,
          codeCommitSha: null,
          codeBranch: null,
          tags: ["dsh"],
          metadata: matched.modelsUsed.length > 0 ? { modelsUsed: matched.modelsUsed } : undefined,
          createdAt: matched.firstTimestamp,
          updatedAt: matched.lastTimestamp,
        },
        projectPath: matched.cwd,
        turns: matched.turns,
        artifacts: [],
        contextMarkdown: synthesizeMarkdownContext({
          harness: "dsh",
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
        harness: "dsh",
        displayName: "DeepSeek Harness",
        snapshot,
        options: restoreOpts,
        cliCommand: "dsh",
      });
    },
  };
}
