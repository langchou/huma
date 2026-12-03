import { existsSync, readdirSync, readFileSync } from "node:fs";
import { basename, dirname, join, resolve } from "node:path";
import type { AppendTurnInput, HistoricalSessionSnapshot } from "@huma/core";
import { buildTurnsFromGenericRecords } from "../shared/message-parser.ts";
import {
  type AdapterRuntimeOptions,
  createHandoffRestore,
  deriveSessionTitle,
  findBinary,
  findMacApp,
  listSqliteColumns,
  listSqliteTables,
  normalizeTimestamp,
  pathsMatchProject,
  resolveAdapterEnv,
  safeStatMtimeIso,
  synthesizeMarkdownContext,
  walkFiles,
  withReadonlySqlite,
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

interface ParsedCursorSession {
  sessionId: string;
  cwd: string | null;
  title: string;
  turns: AppendTurnInput[];
  modelsUsed: string[];
  firstTimestamp: string;
  lastTimestamp: string;
}

function tryParseJsonOrHexJson(raw: unknown): Record<string, unknown> | null {
  if (typeof raw === "string") {
    const trimmed = raw.trim();
    if (!trimmed) return null;
    try {
      const direct = JSON.parse(trimmed);
      if (direct && typeof direct === "object" && !Array.isArray(direct)) {
        return direct as Record<string, unknown>;
      }
    } catch {
      // Try hex-encoded UTF-8 JSON (used by Cursor CLI store.db meta table)
      if (/^[0-9a-fA-F]+$/.test(trimmed) && trimmed.length % 2 === 0) {
        try {
          const decoded = Buffer.from(trimmed, "hex").toString("utf-8");
          const parsed = JSON.parse(decoded);
          if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
            return parsed as Record<string, unknown>;
          }
        } catch {
          return null;
        }
      }
    }
  } else if (raw instanceof Uint8Array) {
    const asText = Buffer.from(raw).toString("utf-8").trim();
    if (asText.startsWith("{")) {
      try {
        const parsed = JSON.parse(asText);
        if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
          return parsed as Record<string, unknown>;
        }
      } catch {
        return null;
      }
    }
  }
  return null;
}

function parseCursorEditorJsonl(
  filePath: string,
  options?: ExportSessionOptions,
): ParsedCursorSession | null {
  let rawText: string;
  try {
    rawText = readFileSync(filePath, "utf-8");
  } catch {
    return null;
  }

  const baseId = basename(filePath, ".jsonl");
  const parentName = basename(dirname(filePath));
  const sessionId = baseId === "transcript" || baseId === "messages" ? parentName : baseId;
  let cwd: string | null = null;
  let explicitTitle: string | null = null;
  const records: Array<Record<string, unknown>> = [];

  for (const line of rawText.split(/\r?\n/)) {
    const trimmed = line.trim();
    if (!trimmed) continue;
    try {
      const obj = JSON.parse(trimmed) as Record<string, unknown>;
      if (!cwd && typeof obj.cwd === "string" && obj.cwd.trim()) cwd = obj.cwd.trim();
      if (!cwd && typeof obj.workspacePath === "string" && obj.workspacePath.trim()) {
        cwd = obj.workspacePath.trim();
      }
      if (!explicitTitle && typeof obj.title === "string" && obj.title.trim()) {
        explicitTitle = obj.title.trim();
      }
      records.push(obj);
    } catch {
      // ignore malformed JSONL line
    }
  }

  const built = buildTurnsFromGenericRecords("cursor", records, options);
  const mtimeIso = safeStatMtimeIso(filePath);
  return {
    sessionId,
    cwd,
    title: deriveSessionTitle([explicitTitle, built.firstUserText], "Cursor", sessionId),
    turns: built.turns,
    modelsUsed: built.modelsUsed,
    firstTimestamp: built.firstTimestamp ?? mtimeIso,
    lastTimestamp: built.lastTimestamp ?? mtimeIso,
  };
}

function parseCursorCliChatDir(
  chatDir: string,
  options?: ExportSessionOptions,
): ParsedCursorSession | null {
  const fallbackId = basename(chatDir);
  const metaJsonPath = join(chatDir, "meta.json");
  const storeDbPath = join(chatDir, "store.db");

  let sessionId = fallbackId;
  let cwd: string | null = null;
  let explicitTitle: string | null = null;
  let metaCreatedAt: string | null = null;
  let metaUpdatedAt: string | null = null;

  if (existsSync(metaJsonPath)) {
    try {
      const meta = JSON.parse(readFileSync(metaJsonPath, "utf-8")) as Record<string, unknown>;
      if (typeof meta.agentId === "string" && meta.agentId.trim()) sessionId = meta.agentId.trim();
      else if (typeof meta.id === "string" && meta.id.trim()) sessionId = meta.id.trim();
      if (typeof meta.name === "string" && meta.name.trim()) explicitTitle = meta.name.trim();
      else if (typeof meta.title === "string" && meta.title.trim()) explicitTitle = meta.title.trim();
      if (typeof meta.cwd === "string" && meta.cwd.trim()) cwd = meta.cwd.trim();
      else if (typeof meta.workspacePath === "string" && meta.workspacePath.trim()) {
        cwd = meta.workspacePath.trim();
      }
      metaCreatedAt = normalizeTimestamp(meta.createdAt ?? meta.created_at);
      metaUpdatedAt = normalizeTimestamp(meta.updatedAt ?? meta.updated_at);
    } catch {
      // ignore invalid meta.json
    }
  }

  const records: Array<Record<string, unknown>> = [];
  if (existsSync(storeDbPath)) {
    withReadonlySqlite(
      storeDbPath,
      (db) => {
        const tables = listSqliteTables(db);
        if (tables.has("meta")) {
          const metaCols = listSqliteColumns(db, "meta");
          if (metaCols.has("value")) {
            const rows = db.query<{ value: unknown }, []>("SELECT value FROM meta").all();
            for (const r of rows) {
              const obj = tryParseJsonOrHexJson(r.value);
              if (!obj) continue;
              if (typeof obj.agentId === "string" && obj.agentId.trim()) {
                sessionId = obj.agentId.trim();
              }
              if (!explicitTitle && typeof obj.name === "string" && obj.name.trim()) {
                explicitTitle = obj.name.trim();
              }
              if (!cwd && typeof obj.cwd === "string" && obj.cwd.trim()) {
                cwd = obj.cwd.trim();
              }
              if (!metaCreatedAt) metaCreatedAt = normalizeTimestamp(obj.createdAt);
              if (!metaUpdatedAt) metaUpdatedAt = normalizeTimestamp(obj.updatedAt);
            }
          }
        }

        if (tables.has("blobs")) {
          const blobCols = listSqliteColumns(db, "blobs");
          if (blobCols.has("data")) {
            const rows = db
              .query<{ data: unknown }, []>("SELECT data FROM blobs ORDER BY rowid ASC")
              .all();
            for (const r of rows) {
              const obj = tryParseJsonOrHexJson(r.data);
              if (!obj) continue;
              if (typeof obj.role === "string" || obj.message) {
                records.push(obj);
              }
            }
          }
        } else if (tables.has("messages")) {
          const msgCols = listSqliteColumns(db, "messages");
          const selectParts = [
            msgCols.has("role") ? "role" : "NULL AS role",
            msgCols.has("content") ? "content" : "NULL AS content",
            msgCols.has("model") ? "model" : "NULL AS model",
            msgCols.has("timestamp")
              ? "timestamp"
              : msgCols.has("created_at")
                ? "created_at AS timestamp"
                : "NULL AS timestamp",
          ];
          const rows = db
            .query<Record<string, unknown>, []>(
              `SELECT ${selectParts.join(", ")} FROM messages ORDER BY rowid ASC`,
            )
            .all();
          records.push(...rows);
        }
      },
      undefined,
    );
  }

  const built = buildTurnsFromGenericRecords("cursor", records, options);
  const mtimeIso = safeStatMtimeIso(existsSync(storeDbPath) ? storeDbPath : chatDir);
  return {
    sessionId,
    cwd,
    title: deriveSessionTitle([explicitTitle, built.firstUserText], "Cursor", sessionId),
    turns: built.turns,
    modelsUsed: built.modelsUsed,
    firstTimestamp: metaCreatedAt ?? built.firstTimestamp ?? mtimeIso,
    lastTimestamp: metaUpdatedAt ?? built.lastTimestamp ?? mtimeIso,
  };
}

export function createCursorAdapter(options?: AdapterRuntimeOptions): HarnessAdapter {
  const ctx = resolveAdapterEnv(options);
  const cursorDir = ctx.env.CURSOR_CONFIG_DIR?.trim()
    ? resolve(ctx.env.CURSOR_CONFIG_DIR.trim())
    : join(ctx.homeDir, ".cursor");
  const chatsDir = join(cursorDir, "chats");
  const projectsDir = join(cursorDir, "projects");

  const loadAllSessions = (exportOpts?: ExportSessionOptions): ParsedCursorSession[] => {
    const byId = new Map<string, ParsedCursorSession>();
    const add = (parsed: ParsedCursorSession | null) => {
      if (!parsed || parsed.turns.length === 0) return;
      const prev = byId.get(parsed.sessionId);
      if (!prev || parsed.lastTimestamp.localeCompare(prev.lastTimestamp) > 0) {
        byId.set(parsed.sessionId, parsed);
      }
    };

    // 1. CLI chats: ~/.cursor/chats/<md5>/<id>/{store.db, meta.json}
    if (existsSync(chatsDir)) {
      try {
        for (const md5Entry of readdirSync(chatsDir, { withFileTypes: true })) {
          if (!md5Entry.isDirectory()) continue;
          const md5Path = join(chatsDir, md5Entry.name);
          let subEntries;
          try {
            subEntries = readdirSync(md5Path, { withFileTypes: true });
          } catch {
            continue;
          }
          for (const sub of subEntries) {
            if (!sub.isDirectory()) continue;
            const chatDir = join(md5Path, sub.name);
            if (existsSync(join(chatDir, "store.db")) || existsSync(join(chatDir, "meta.json"))) {
              add(parseCursorCliChatDir(chatDir, exportOpts));
            }
          }
        }
      } catch {
        // ignore unreadable chats dir
      }
    }

    // 2. Editor transcripts: ~/.cursor/projects/*/agent-transcripts/**/*.jsonl
    if (existsSync(projectsDir)) {
      try {
        for (const projEntry of readdirSync(projectsDir, { withFileTypes: true })) {
          if (!projEntry.isDirectory()) continue;
          const transcriptsDir = join(projectsDir, projEntry.name, "agent-transcripts");
          if (!existsSync(transcriptsDir)) continue;
          const jsonlFiles = walkFiles(transcriptsDir, (_abs, name) => name.endsWith(".jsonl"), 5);
          for (const filePath of jsonlFiles) {
            add(parseCursorEditorJsonl(filePath, exportOpts));
          }
        }
      } catch {
        // ignore unreadable projects dir
      }
    }

    return Array.from(byId.values());
  };

  return {
    id: "cursor",
    displayName: "Cursor",

    async detect(): Promise<HarnessDetectionResult> {
      if (existsSync(projectsDir)) {
        return { harness: "cursor", displayName: "Cursor", detected: true, dataDir: projectsDir };
      }
      if (existsSync(chatsDir)) {
        return { harness: "cursor", displayName: "Cursor", detected: true, dataDir: chatsDir };
      }
      if (existsSync(join(cursorDir, "cli-config.json"))) {
        return { harness: "cursor", displayName: "Cursor", detected: true, dataDir: cursorDir };
      }
      const bin = findBinary("cursor-agent", ctx);
      if (bin) {
        return {
          harness: "cursor",
          displayName: "Cursor",
          detected: true,
          dataDir: existsSync(cursorDir) ? cursorDir : bin,
        };
      }
      const macApp = findMacApp(["Cursor.app"], ctx);
      if (macApp) {
        return {
          harness: "cursor",
          displayName: "Cursor",
          detected: true,
          dataDir: existsSync(cursorDir) ? cursorDir : macApp,
        };
      }
      return { harness: "cursor", displayName: "Cursor", detected: false, dataDir: null };
    },

    async listSessions(filter?: ListSessionsFilter): Promise<RawHarnessSessionSummary[]> {
      const sessions = loadAllSessions();
      const summaries: RawHarnessSessionSummary[] = [];

      for (const s of sessions) {
        if (filter?.projectPath && !pathsMatchProject(s.cwd, filter.projectPath)) continue;
        summaries.push({
          harness: "cursor",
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
        throw new Error(`Cursor session "${conversationId}" not found.`);
      }
      return {
        meta: {
          title: matched.title,
          sourceHarness: "cursor",
          sourceConversationId: matched.sessionId,
          codeCommitSha: null,
          codeBranch: null,
          tags: ["cursor"],
          metadata: matched.modelsUsed.length > 0 ? { modelsUsed: matched.modelsUsed } : undefined,
          createdAt: matched.firstTimestamp,
          updatedAt: matched.lastTimestamp,
        },
        projectPath: matched.cwd,
        turns: matched.turns,
        artifacts: [],
        contextMarkdown: synthesizeMarkdownContext({
          harness: "cursor",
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
        harness: "cursor",
        displayName: "Cursor",
        snapshot,
        options: restoreOpts,
        cliCommand: "cursor-agent",
      });
    },
  };
}
