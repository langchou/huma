import { existsSync, readFileSync } from "node:fs";
import { basename, dirname, join, resolve } from "node:path";
import type { AppendTurnInput, HarnessType, HistoricalSessionSnapshot } from "@huma/core";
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
  resolveAppDataDirs,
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

interface ParsedSecondarySession {
  sessionId: string;
  cwd: string | null;
  title: string;
  turns: AppendTurnInput[];
  modelsUsed: string[];
  firstTimestamp: string;
  lastTimestamp: string;
}

function parseJsonValueIfString(val: unknown): unknown {
  if (typeof val !== "string") return val;
  const trimmed = val.trim();
  if (!trimmed || (!trimmed.startsWith("[") && !trimmed.startsWith("{"))) {
    return val;
  }
  try {
    return JSON.parse(trimmed);
  } catch {
    return val;
  }
}

function extractRecordsFromJsonBlob(raw: unknown): Array<Record<string, unknown>> {
  const parsed = parseJsonValueIfString(raw);
  if (Array.isArray(parsed)) {
    return parsed.filter((x): x is Record<string, unknown> => Boolean(x && typeof x === "object"));
  }
  if (parsed && typeof parsed === "object") {
    const obj = parsed as Record<string, unknown>;
    for (const key of ["messages", "history", "turns", "items", "conversation"]) {
      if (Array.isArray(obj[key])) {
        return (obj[key] as unknown[]).filter(
          (x): x is Record<string, unknown> => Boolean(x && typeof x === "object"),
        );
      }
    }
  }
  return [];
}

/**
 * Flexible strictly-readonly SQLite session reader supporting:
 * 1) Session table + separate message table (`sessions`/`agent_sessions`/`threads`/`t_conversations` + `messages`)
 * 2) Session table with embedded JSON `messages`/`data`/`history` column
 * 3) Flat message table grouped by `session_id`/`thread_id`/`chat_id`/`conversation_id`
 */
function readFlexibleSqliteSessions(params: {
  harness: HarnessType;
  displayName: string;
  dbPath: string;
  sessionTableCandidates: string[];
  messageTableCandidates: string[];
  options?: ExportSessionOptions;
}): ParsedSecondarySession[] {
  const { harness, displayName, dbPath, sessionTableCandidates, messageTableCandidates, options } =
    params;

  return withReadonlySqlite(
    dbPath,
    (db) => {
      const tables = listSqliteTables(db);
      const sessTable = sessionTableCandidates.find((t) => tables.has(t)) ?? null;
      const msgTable = messageTableCandidates.find((t) => tables.has(t)) ?? null;

      const pick = (set: Set<string>, candidates: string[], alias: string) => {
        for (const c of candidates) {
          if (set.has(c)) return `${c} AS ${alias}`;
        }
        return `NULL AS ${alias}`;
      };

      const mtimeIso = safeStatMtimeIso(dbPath);
      const results: ParsedSecondarySession[] = [];

      if (sessTable) {
        const sCols = listSqliteColumns(db, sessTable);
        const idCol = ["id", "session_id", "thread_id", "conversation_id", "conv_id"].find((c) =>
          sCols.has(c),
        );
        if (idCol) {
          const rows = db
            .query<
              {
                id: string;
                title: string | null;
                cwd: string | null;
                model: string | null;
                created_at: number | string | null;
                updated_at: number | string | null;
                payload: string | null;
              },
              []
            >(
              `SELECT
                ${idCol} AS id,
                ${pick(sCols, ["title", "name", "subject", "summary", "conv_title"], "title")},
                ${pick(sCols, ["cwd", "working_dir", "workspace_path", "project_path", "directory"], "cwd")},
                ${pick(sCols, ["model", "model_id", "model_name"], "model")},
                ${pick(sCols, ["created_at", "started_at", "create_time", "timestamp"], "created_at")},
                ${pick(sCols, ["updated_at", "last_active_at", "update_time", "modified_at"], "updated_at")},
                ${pick(sCols, ["messages", "history", "data", "content", "payload", "state"], "payload")}
               FROM ${sessTable}`,
            )
            .all();

          const mCols = msgTable ? listSqliteColumns(db, msgTable) : new Set<string>();
          const fkCol = msgTable
            ? ["session_id", "thread_id", "conversation_id", "conv_id", "chat_id"].find((c) =>
                mCols.has(c),
              ) ?? null
            : null;
          const mOrder = mCols.has("seq")
            ? "seq ASC, rowid ASC"
            : mCols.has("created_at")
              ? "created_at ASC, rowid ASC"
              : mCols.has("timestamp")
                ? "timestamp ASC, rowid ASC"
                : "rowid ASC";

          for (const row of rows) {
            if (!row.id) continue;
            const records: Array<Record<string, unknown>> = [];

            if (msgTable && fkCol) {
              const mRows = db
                .query<
                  {
                    role: string | null;
                    content: string | null;
                    thinking: string | null;
                    tool_calls: string | null;
                    model: string | null;
                    created_at: number | string | null;
                    data: string | null;
                  },
                  [string]
                >(
                  `SELECT
                    ${pick(mCols, ["role", "sender", "author", "type"], "role")},
                    ${pick(mCols, ["content", "text", "body", "message"], "content")},
                    ${pick(mCols, ["thinking", "reasoning", "reasoning_content"], "thinking")},
                    ${pick(mCols, ["tool_calls", "toolCalls"], "tool_calls")},
                    ${pick(mCols, ["model", "model_id"], "model")},
                    ${pick(mCols, ["created_at", "timestamp", "create_time"], "created_at")},
                    ${pick(mCols, ["data", "payload", "metadata"], "data")}
                   FROM ${msgTable} WHERE ${fkCol} = ? ORDER BY ${mOrder}`,
                )
                .all(String(row.id));

              for (const m of mRows) {
                let rec: Record<string, unknown> = {};
                const parsedData = parseJsonValueIfString(m.data);
                if (parsedData && typeof parsedData === "object" && !Array.isArray(parsedData)) {
                  rec = { ...(parsedData as Record<string, unknown>) };
                }
                if (!rec.role && m.role) rec.role = m.role;
                if (rec.content === undefined && m.content !== null) {
                  rec.content = parseJsonValueIfString(m.content);
                }
                if (!rec.thinking && m.thinking) rec.thinking = m.thinking;
                if (!rec.tool_calls && m.tool_calls) rec.tool_calls = m.tool_calls;
                if (!rec.model && (m.model ?? row.model)) rec.model = m.model ?? row.model;
                if (!rec.timestamp && m.created_at !== null) rec.timestamp = m.created_at;
                records.push(rec);
              }
            }

            if (records.length === 0 && row.payload) {
              records.push(...extractRecordsFromJsonBlob(row.payload));
            }

            const built = buildTurnsFromGenericRecords(harness, records, options);
            if (built.turns.length === 0) continue;

            const modelsUsed = Array.from(
              new Set([...built.modelsUsed, ...(row.model?.trim() ? [row.model.trim()] : [])]),
            ).sort();
            const firstTs = normalizeTimestamp(row.created_at) ?? built.firstTimestamp ?? mtimeIso;
            const lastTs = normalizeTimestamp(row.updated_at) ?? built.lastTimestamp ?? firstTs;

            results.push({
              sessionId: String(row.id),
              cwd: row.cwd && row.cwd.trim() ? row.cwd.trim() : null,
              title: deriveSessionTitle([row.title, built.firstUserText], displayName, String(row.id)),
              turns: built.turns,
              modelsUsed,
              firstTimestamp: firstTs,
              lastTimestamp: lastTs,
            });
          }

          if (results.length > 0) {
            return results;
          }
        }
      }

      // Fallback: flat message table grouped by session/thread/chat/bot ID
      if (msgTable) {
        const mCols = listSqliteColumns(db, msgTable);
        const groupCol = ["session_id", "thread_id", "chat_id", "conversation_id", "bot_id"].find(
          (c) => mCols.has(c),
        );
        const orderExpr = mCols.has("created_at")
          ? "created_at ASC, rowid ASC"
          : mCols.has("timestamp")
            ? "timestamp ASC, rowid ASC"
            : "rowid ASC";

        const rows = db
          .query<
            {
              group_id: string | null;
              role: string | null;
              content: string | null;
              thinking: string | null;
              model: string | null;
              cwd: string | null;
              created_at: number | string | null;
            },
            []
          >(
            `SELECT
              ${groupCol ? `${groupCol} AS group_id` : "'default' AS group_id"},
              ${pick(mCols, ["role", "sender", "author", "direction"], "role")},
              ${pick(mCols, ["content", "text", "body", "message"], "content")},
              ${pick(mCols, ["thinking", "reasoning"], "thinking")},
              ${pick(mCols, ["model", "model_id"], "model")},
              ${pick(mCols, ["cwd", "workspace_path"], "cwd")},
              ${pick(mCols, ["created_at", "timestamp"], "created_at")}
             FROM ${msgTable} ORDER BY ${orderExpr}`,
          )
          .all();

        const grouped = new Map<string, typeof rows>();
        for (const r of rows) {
          const gid = r.group_id ? String(r.group_id) : "default";
          const list = grouped.get(gid) ?? [];
          list.push(r);
          grouped.set(gid, list);
        }

        for (const [gid, groupRows] of grouped.entries()) {
          const records: Array<Record<string, unknown>> = groupRows.map((r) => ({
            role:
              r.role === "inbound" || r.role === "incoming"
                ? "user"
                : r.role === "outbound" || r.role === "outgoing"
                  ? "assistant"
                  : r.role,
            content: parseJsonValueIfString(r.content),
            thinking: r.thinking,
            model: r.model,
            timestamp: r.created_at,
          }));
          const built = buildTurnsFromGenericRecords(harness, records, options);
          if (built.turns.length === 0) continue;
          const cwd = groupRows.find((r) => r.cwd && r.cwd.trim())?.cwd?.trim() ?? null;
          results.push({
            sessionId: gid,
            cwd,
            title: deriveSessionTitle([built.firstUserText], displayName, gid),
            turns: built.turns,
            modelsUsed: built.modelsUsed,
            firstTimestamp: built.firstTimestamp ?? mtimeIso,
            lastTimestamp: built.lastTimestamp ?? mtimeIso,
          });
        }
      }

      return results;
    },
    [],
  );
}

function createSecondarySqliteAdapter(config: {
  id: HarnessType;
  displayName: string;
  dbPaths: () => string[];
  detect: () => Promise<HarnessDetectionResult>;
  sessionTableCandidates: string[];
  messageTableCandidates: string[];
  cliCommand?: string;
}): HarnessAdapter {
  const loadAll = (exportOpts?: ExportSessionOptions): ParsedSecondarySession[] => {
    const byId = new Map<string, ParsedSecondarySession>();
    for (const dbPath of config.dbPaths()) {
      if (!existsSync(dbPath)) continue;
      for (const s of readFlexibleSqliteSessions({
        harness: config.id,
        displayName: config.displayName,
        dbPath,
        sessionTableCandidates: config.sessionTableCandidates,
        messageTableCandidates: config.messageTableCandidates,
        options: exportOpts,
      })) {
        const prev = byId.get(s.sessionId);
        if (!prev || s.lastTimestamp.localeCompare(prev.lastTimestamp) > 0) {
          byId.set(s.sessionId, s);
        }
      }
    }
    return Array.from(byId.values());
  };

  return {
    id: config.id,
    displayName: config.displayName,
    detect: config.detect,

    async listSessions(filter?: ListSessionsFilter): Promise<RawHarnessSessionSummary[]> {
      const summaries: RawHarnessSessionSummary[] = [];
      for (const s of loadAll()) {
        if (s.turns.length === 0) continue;
        if (filter?.projectPath && !pathsMatchProject(s.cwd, filter.projectPath)) continue;
        summaries.push({
          harness: config.id,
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
      const matched = loadAll(exportOpts).find((s) => s.sessionId === conversationId);
      if (!matched) {
        throw new Error(`${config.displayName} session "${conversationId}" not found.`);
      }
      return {
        meta: {
          title: matched.title,
          sourceHarness: config.id,
          sourceConversationId: matched.sessionId,
          codeCommitSha: null,
          codeBranch: null,
          tags: [config.id],
          metadata: matched.modelsUsed.length > 0 ? { modelsUsed: matched.modelsUsed } : undefined,
          createdAt: matched.firstTimestamp,
          updatedAt: matched.lastTimestamp,
        },
        projectPath: matched.cwd,
        turns: matched.turns,
        artifacts: [],
        contextMarkdown: synthesizeMarkdownContext({
          harness: config.id,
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
        harness: config.id,
        displayName: config.displayName,
        snapshot,
        options: restoreOpts,
        cliCommand: config.cliCommand,
      });
    },
  };
}

/**
 * 19. Dim (`$DIMCODE_HOME` / `~/.dimcode-alpha/rust/dimcode.sqlite`)
 */
export function createDimAdapter(options?: AdapterRuntimeOptions): HarnessAdapter {
  const ctx = resolveAdapterEnv(options);
  const dimHome = ctx.env.DIMCODE_HOME?.trim()
    ? resolve(ctx.env.DIMCODE_HOME.trim())
    : join(ctx.homeDir, ".dimcode-alpha");
  const dbPath = join(dimHome, "rust", "dimcode.sqlite");

  return createSecondarySqliteAdapter({
    id: "dim",
    displayName: "Dim",
    dbPaths: () => [dbPath],
    sessionTableCandidates: ["agent_sessions", "sessions"],
    messageTableCandidates: ["agent_messages", "session_messages", "messages"],
    cliCommand: "dima",
    async detect(): Promise<HarnessDetectionResult> {
      if (existsSync(dbPath)) {
        return { harness: "dim", displayName: "Dim", detected: true, dataDir: dbPath };
      }
      if (existsSync(dimHome)) {
        return { harness: "dim", displayName: "Dim", detected: true, dataDir: dimHome };
      }
      const bin = findBinary("dima", ctx);
      if (bin) {
        return { harness: "dim", displayName: "Dim", detected: true, dataDir: bin };
      }
      return { harness: "dim", displayName: "Dim", detected: false, dataDir: null };
    },
  });
}

/**
 * 20. LiveAgent (`$LIVEAGENT_HOME` / `$K_BRAIN_HOME` / `~/.liveagent/sessions/<proj>/<id>/session.jsonl`)
 */
export function createLiveAgentAdapter(options?: AdapterRuntimeOptions): HarnessAdapter {
  const ctx = resolveAdapterEnv(options);
  const rootCandidates: string[] = [];
  if (ctx.env.LIVEAGENT_HOME?.trim()) rootCandidates.push(resolve(ctx.env.LIVEAGENT_HOME.trim()));
  if (ctx.env.K_BRAIN_HOME?.trim()) rootCandidates.push(resolve(ctx.env.K_BRAIN_HOME.trim()));
  rootCandidates.push(join(ctx.homeDir, ".liveagent"));
  if (ctx.platform === "win32" && ctx.env.LOCALAPPDATA?.trim()) {
    rootCandidates.push(join(resolve(ctx.env.LOCALAPPDATA.trim()), "LiveAgent"));
  }
  const uniqueRoots = Array.from(new Set(rootCandidates));

  const parseFile = (
    filePath: string,
    exportOpts?: ExportSessionOptions,
  ): ParsedSecondarySession | null => {
    let raw: string;
    try {
      raw = readFileSync(filePath, "utf-8");
    } catch {
      return null;
    }

    let sessionId = basename(dirname(filePath));
    let cwd: string | null = null;
    let explicitTitle: string | null = null;
    let metaCreated: string | null = null;
    const records: Array<Record<string, unknown>> = [];

    for (const line of raw.split(/\r?\n/)) {
      const trimmed = line.trim();
      if (!trimmed) continue;
      try {
        const obj = JSON.parse(trimmed) as Record<string, unknown>;
        if (obj.type === "session" || obj.type === "meta" || obj.type === "session_start") {
          if (typeof obj.id === "string" && obj.id.trim()) sessionId = obj.id.trim();
          if (!cwd && typeof obj.cwd === "string" && obj.cwd.trim()) cwd = obj.cwd.trim();
          if (!explicitTitle && typeof obj.title === "string" && obj.title.trim()) {
            explicitTitle = obj.title.trim();
          }
          const ts = normalizeTimestamp(obj.timestamp ?? obj.createdAt ?? obj.created_at);
          if (ts && !metaCreated) metaCreated = ts;
          continue;
        }
        if (!cwd && typeof obj.cwd === "string" && obj.cwd.trim()) cwd = obj.cwd.trim();
        if (!explicitTitle && typeof obj.title === "string" && obj.title.trim()) {
          explicitTitle = obj.title.trim();
        }
        records.push(obj);
      } catch {
        // ignore malformed line
      }
    }

    const built = buildTurnsFromGenericRecords("liveagent", records, exportOpts);
    const mtimeIso = safeStatMtimeIso(filePath);
    return {
      sessionId,
      cwd,
      title: deriveSessionTitle([explicitTitle, built.firstUserText], "LiveAgent", sessionId),
      turns: built.turns,
      modelsUsed: built.modelsUsed,
      firstTimestamp: metaCreated ?? built.firstTimestamp ?? mtimeIso,
      lastTimestamp: built.lastTimestamp ?? mtimeIso,
    };
  };

  const findSessionFiles = (): string[] =>
    uniqueRoots.flatMap((root) =>
      walkFiles(
        join(root, "sessions"),
        (_abs, name) => name === "session.jsonl" || name.endsWith(".jsonl"),
        6,
      ),
    );

  return {
    id: "liveagent",
    displayName: "LiveAgent",

    async detect(): Promise<HarnessDetectionResult> {
      for (const root of uniqueRoots) {
        if (existsSync(join(root, "sessions"))) {
          return {
            harness: "liveagent",
            displayName: "LiveAgent",
            detected: true,
            dataDir: join(root, "sessions"),
          };
        }
        if (existsSync(root)) {
          return {
            harness: "liveagent",
            displayName: "LiveAgent",
            detected: true,
            dataDir: root,
          };
        }
      }
      const macApp = findMacApp(["LiveAgent.app"], ctx);
      if (macApp) {
        return {
          harness: "liveagent",
          displayName: "LiveAgent",
          detected: true,
          dataDir: macApp,
        };
      }
      return { harness: "liveagent", displayName: "LiveAgent", detected: false, dataDir: null };
    },

    async listSessions(filter?: ListSessionsFilter): Promise<RawHarnessSessionSummary[]> {
      const summaries: RawHarnessSessionSummary[] = [];
      for (const filePath of findSessionFiles()) {
        const parsed = parseFile(filePath);
        if (!parsed || parsed.turns.length === 0) continue;
        if (filter?.projectPath && !pathsMatchProject(parsed.cwd, filter.projectPath)) continue;
        summaries.push({
          harness: "liveagent",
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
      let matched: ParsedSecondarySession | null = null;
      for (const filePath of findSessionFiles()) {
        const parsed = parseFile(filePath, exportOpts);
        if (parsed && parsed.sessionId === conversationId) {
          matched = parsed;
          break;
        }
      }
      if (!matched) {
        throw new Error(`LiveAgent session "${conversationId}" not found.`);
      }
      return {
        meta: {
          title: matched.title,
          sourceHarness: "liveagent",
          sourceConversationId: matched.sessionId,
          codeCommitSha: null,
          codeBranch: null,
          tags: ["liveagent"],
          metadata: matched.modelsUsed.length > 0 ? { modelsUsed: matched.modelsUsed } : undefined,
          createdAt: matched.firstTimestamp,
          updatedAt: matched.lastTimestamp,
        },
        projectPath: matched.cwd,
        turns: matched.turns,
        artifacts: [],
        contextMarkdown: synthesizeMarkdownContext({
          harness: "liveagent",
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
        harness: "liveagent",
        displayName: "LiveAgent",
        snapshot,
        options: restoreOpts,
      });
    },
  };
}

/**
 * 21. Alma (`<AppData>/alma/chat_threads.db`)
 */
export function createAlmaAdapter(options?: AdapterRuntimeOptions): HarnessAdapter {
  const ctx = resolveAdapterEnv(options);
  const appDirs = resolveAppDataDirs(ctx, ["alma"]);

  return createSecondarySqliteAdapter({
    id: "alma",
    displayName: "Alma",
    dbPaths: () => appDirs.map((d) => join(d, "chat_threads.db")),
    sessionTableCandidates: ["threads", "chat_threads", "conversations", "sessions"],
    messageTableCandidates: ["messages", "chat_messages", "thread_messages"],
    async detect(): Promise<HarnessDetectionResult> {
      for (const dir of appDirs) {
        const dbPath = join(dir, "chat_threads.db");
        if (existsSync(dbPath)) {
          return { harness: "alma", displayName: "Alma", detected: true, dataDir: dbPath };
        }
      }
      for (const dir of appDirs) {
        if (existsSync(dir)) {
          return { harness: "alma", displayName: "Alma", detected: true, dataDir: dir };
        }
      }
      const macApp = findMacApp(["Alma.app"], ctx);
      if (macApp) {
        return { harness: "alma", displayName: "Alma", detected: true, dataDir: macApp };
      }
      return { harness: "alma", displayName: "Alma", detected: false, dataDir: null };
    },
  });
}

/**
 * 22. OpenMausBot (`$OMB_DATA_DIR` / `~/.openmausbot/messages.db`)
 */
export function createOpenMausBotAdapter(options?: AdapterRuntimeOptions): HarnessAdapter {
  const ctx = resolveAdapterEnv(options);
  const roots: string[] = [];
  if (ctx.env.OMB_DATA_DIR?.trim()) roots.push(resolve(ctx.env.OMB_DATA_DIR.trim()));
  roots.push(join(ctx.homeDir, ".openmausbot"));
  if (ctx.platform === "win32" && ctx.env.LOCALAPPDATA?.trim()) {
    roots.push(join(resolve(ctx.env.LOCALAPPDATA.trim()), "openmausbot"));
  }
  const uniqueRoots = Array.from(new Set(roots));

  return createSecondarySqliteAdapter({
    id: "openmausbot",
    displayName: "OpenMausBot",
    dbPaths: () => uniqueRoots.map((r) => join(r, "messages.db")),
    sessionTableCandidates: ["sessions", "threads", "conversations", "chats"],
    messageTableCandidates: ["messages", "chat_messages"],
    async detect(): Promise<HarnessDetectionResult> {
      for (const root of uniqueRoots) {
        const dbPath = join(root, "messages.db");
        if (existsSync(dbPath)) {
          return {
            harness: "openmausbot",
            displayName: "OpenMausBot",
            detected: true,
            dataDir: dbPath,
          };
        }
      }
      for (const root of uniqueRoots) {
        if (existsSync(root)) {
          return {
            harness: "openmausbot",
            displayName: "OpenMausBot",
            detected: true,
            dataDir: root,
          };
        }
      }
      const macApp = findMacApp(["OpenMausBot.app"], ctx);
      if (macApp) {
        return {
          harness: "openmausbot",
          displayName: "OpenMausBot",
          detected: true,
          dataDir: macApp,
        };
      }
      return {
        harness: "openmausbot",
        displayName: "OpenMausBot",
        detected: false,
        dataDir: null,
      };
    },
  });
}

/**
 * 23. CatPaw (`~/.sankuai/CatPawAI/sqliteDB/globalCache.sqlite`)
 */
export function createCatPawAdapter(options?: AdapterRuntimeOptions): HarnessAdapter {
  const ctx = resolveAdapterEnv(options);
  const dbPath = join(ctx.homeDir, ".sankuai", "CatPawAI", "sqliteDB", "globalCache.sqlite");

  return createSecondarySqliteAdapter({
    id: "catpaw",
    displayName: "CatPaw",
    dbPaths: () => [dbPath],
    sessionTableCandidates: ["t_conversations", "conversations", "sessions"],
    messageTableCandidates: ["t_messages", "messages", "t_conversation_messages"],
    async detect(): Promise<HarnessDetectionResult> {
      if (existsSync(dbPath)) {
        return { harness: "catpaw", displayName: "CatPaw", detected: true, dataDir: dbPath };
      }
      return { harness: "catpaw", displayName: "CatPaw", detected: false, dataDir: null };
    },
  });
}
