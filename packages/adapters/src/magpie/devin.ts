import { existsSync, readdirSync, readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import type { AppendTurnInput, HistoricalSessionSnapshot } from "@huma/core";
import { buildTurnsFromGenericRecords } from "../shared/message-parser.ts";
import {
  type AdapterRuntimeOptions,
  createHandoffRestore,
  deriveSessionTitle,
  findBinary,
  listSqliteColumns,
  listSqliteTables,
  normalizeTimestamp,
  pathsMatchProject,
  resolveAdapterEnv,
  resolveXdgConfigHome,
  resolveXdgDataHome,
  safeStatMtimeIso,
  synthesizeMarkdownContext,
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

interface ParsedDevinSession {
  sessionId: string;
  cwd: string | null;
  title: string;
  turns: AppendTurnInput[];
  modelsUsed: string[];
  firstTimestamp: string;
  lastTimestamp: string;
}

function readDevinSqliteDb(
  dbPath: string,
  options?: ExportSessionOptions,
): ParsedDevinSession[] {
  return withReadonlySqlite(
    dbPath,
    (db) => {
      const tables = listSqliteTables(db);
      if (!tables.has("sessions")) return [];
      const msgTable = tables.has("message_nodes")
        ? "message_nodes"
        : tables.has("messages")
          ? "messages"
          : null;
      if (!msgTable) return [];

      const sessCols = listSqliteColumns(db, "sessions");
      const msgCols = listSqliteColumns(db, msgTable);
      const pick = (set: Set<string>, names: string[], alias: string) => {
        for (const n of names) {
          if (set.has(n)) return `${n} AS ${alias}`;
        }
        return `NULL AS ${alias}`;
      };

      const sessRows = db
        .query<
          {
            id: string;
            title: string | null;
            cwd: string | null;
            model: string | null;
            created_at: number | string | null;
            updated_at: number | string | null;
          },
          []
        >(
          `SELECT
            ${pick(sessCols, ["id", "session_id"], "id")},
            ${pick(sessCols, ["title", "name", "summary"], "title")},
            ${pick(sessCols, ["cwd", "working_dir", "repo_path", "workspace_path"], "cwd")},
            ${pick(sessCols, ["model", "model_name"], "model")},
            ${pick(sessCols, ["created_at", "started_at", "timestamp"], "created_at")},
            ${pick(sessCols, ["updated_at", "last_activity_at"], "updated_at")}
           FROM sessions`,
        )
        .all();

      const fkCol = msgCols.has("session_id") ? "session_id" : null;
      if (!fkCol) return [];
      const orderExpr = msgCols.has("created_at")
        ? "created_at ASC, rowid ASC"
        : msgCols.has("timestamp")
          ? "timestamp ASC, rowid ASC"
          : "rowid ASC";

      const results: ParsedDevinSession[] = [];
      for (const row of sessRows) {
        if (!row.id) continue;
        const msgRows = db
          .query<
            {
              role: string | null;
              content: string | null;
              data: string | null;
              model: string | null;
              created_at: number | string | null;
            },
            [string]
          >(
            `SELECT
              ${pick(msgCols, ["role", "sender", "type"], "role")},
              ${pick(msgCols, ["content", "text", "message"], "content")},
              ${pick(msgCols, ["data", "payload", "json"], "data")},
              ${pick(msgCols, ["model"], "model")},
              ${pick(msgCols, ["created_at", "timestamp"], "created_at")}
             FROM ${msgTable} WHERE ${fkCol} = ? ORDER BY ${orderExpr}`,
          )
          .all(row.id);

        const records: Array<Record<string, unknown>> = [];
        for (const m of msgRows) {
          let rec: Record<string, unknown> = {};
          if (m.data) {
            try {
              const parsed = JSON.parse(m.data);
              if (parsed && typeof parsed === "object") rec = { ...(parsed as Record<string, unknown>) };
            } catch {
              // ignore
            }
          }
          if (!rec.role && m.role) rec.role = m.role;
          if (rec.content === undefined && m.content !== null) {
            try {
              const parsed = JSON.parse(m.content);
              rec.content =
                Array.isArray(parsed) || (parsed && typeof parsed === "object")
                  ? parsed
                  : m.content;
            } catch {
              rec.content = m.content;
            }
          }
          if (!rec.model && (m.model ?? row.model)) rec.model = m.model ?? row.model;
          if (!rec.timestamp && m.created_at !== null) rec.timestamp = m.created_at;
          records.push(rec);
        }

        const built = buildTurnsFromGenericRecords("devin", records, options);
        const nowIso = new Date().toISOString();
        const firstTs = normalizeTimestamp(row.created_at) ?? built.firstTimestamp ?? nowIso;
        const lastTs = normalizeTimestamp(row.updated_at) ?? built.lastTimestamp ?? firstTs;

        results.push({
          sessionId: row.id,
          cwd: row.cwd && row.cwd.trim() ? row.cwd.trim() : null,
          title: deriveSessionTitle([row.title, built.firstUserText], "Devin", row.id),
          turns: built.turns,
          modelsUsed: built.modelsUsed,
          firstTimestamp: firstTs,
          lastTimestamp: lastTs,
        });
      }
      return results;
    },
    [],
  );
}

function parseDevinLogDir(
  sessionDir: string,
  dirId: string,
  options?: ExportSessionOptions,
): ParsedDevinSession | null {
  const logPath = join(sessionDir, "log.jsonl");
  if (!existsSync(logPath)) return null;

  let sessionId = dirId;
  let cwd: string | null = null;
  let explicitTitle: string | null = null;
  let metaCreated: string | null = null;
  let metaUpdated: string | null = null;

  const metaPath = join(sessionDir, "meta.json");
  if (existsSync(metaPath)) {
    try {
      const meta = JSON.parse(readFileSync(metaPath, "utf-8")) as Record<string, unknown>;
      if (typeof meta.id === "string" && meta.id.trim()) sessionId = meta.id.trim();
      if (typeof meta.title === "string" && meta.title.trim()) explicitTitle = meta.title.trim();
      if (typeof meta.cwd === "string" && meta.cwd.trim()) cwd = meta.cwd.trim();
      else if (typeof meta.working_dir === "string" && meta.working_dir.trim()) {
        cwd = meta.working_dir.trim();
      }
      metaCreated = normalizeTimestamp(meta.created_at ?? meta.createdAt);
      metaUpdated = normalizeTimestamp(meta.updated_at ?? meta.updatedAt);
    } catch {
      // ignore invalid meta.json
    }
  }

  const records: Array<Record<string, unknown>> = [];
  try {
    const raw = readFileSync(logPath, "utf-8");
    for (const line of raw.split(/\r?\n/)) {
      const trimmed = line.trim();
      if (!trimmed) continue;
      try {
        const entry = JSON.parse(trimmed) as Record<string, unknown>;
        if (!cwd && typeof entry.cwd === "string" && entry.cwd.trim()) cwd = entry.cwd.trim();
        if (!explicitTitle && typeof entry.title === "string" && entry.title.trim()) {
          explicitTitle = entry.title.trim();
        }
        records.push(entry);
      } catch {
        // ignore malformed line
      }
    }
  } catch {
    return null;
  }

  const built = buildTurnsFromGenericRecords("devin", records, options);
  const mtimeIso = safeStatMtimeIso(logPath);
  return {
    sessionId,
    cwd,
    title: deriveSessionTitle([explicitTitle, built.firstUserText], "Devin", sessionId),
    turns: built.turns,
    modelsUsed: built.modelsUsed,
    firstTimestamp: metaCreated ?? built.firstTimestamp ?? mtimeIso,
    lastTimestamp: metaUpdated ?? built.lastTimestamp ?? mtimeIso,
  };
}

export function createDevinAdapter(options?: AdapterRuntimeOptions): HarnessAdapter {
  const ctx = resolveAdapterEnv(options);
  const configDir =
    ctx.platform === "win32" && ctx.env.APPDATA?.trim()
      ? join(resolve(ctx.env.APPDATA.trim()), "devin")
      : join(resolveXdgConfigHome(ctx), "devin");

  const cliRoots: string[] = [];
  if (ctx.env.DEVIN_SESSIONS_DIR?.trim()) {
    const envBase = resolve(ctx.env.DEVIN_SESSIONS_DIR.trim());
    cliRoots.push(join(envBase, "cli"), envBase);
  }
  cliRoots.push(join(resolveXdgDataHome(ctx), "devin", "cli"));
  if (ctx.platform === "win32" && ctx.env.APPDATA?.trim()) {
    cliRoots.push(join(resolve(ctx.env.APPDATA.trim()), "devin", "cli"));
  }
  const uniqueCliRoots = Array.from(new Set(cliRoots));

  const loadAllSessions = (exportOpts?: ExportSessionOptions): ParsedDevinSession[] => {
    const byId = new Map<string, ParsedDevinSession>();
    const merge = (list: ParsedDevinSession[]) => {
      for (const item of list) {
        if (item.turns.length === 0) continue;
        const prev = byId.get(item.sessionId);
        if (!prev || item.turns.length > prev.turns.length) {
          byId.set(item.sessionId, item);
        }
      }
    };

    for (const root of uniqueCliRoots) {
      const dbPath = join(root, "sessions.db");
      if (existsSync(dbPath)) {
        merge(readDevinSqliteDb(dbPath, exportOpts));
      }
      const sessionsDir = join(root, "sessions");
      if (existsSync(sessionsDir)) {
        try {
          for (const entry of readdirSync(sessionsDir, { withFileTypes: true })) {
            if (!entry.isDirectory()) continue;
            const parsed = parseDevinLogDir(join(sessionsDir, entry.name), entry.name, exportOpts);
            if (parsed) merge([parsed]);
          }
        } catch {
          // ignore
        }
      }
    }

    return Array.from(byId.values());
  };

  return {
    id: "devin",
    displayName: "Devin",

    async detect(): Promise<HarnessDetectionResult> {
      for (const root of uniqueCliRoots) {
        if (existsSync(join(root, "sessions.db"))) {
          return {
            harness: "devin",
            displayName: "Devin",
            detected: true,
            dataDir: join(root, "sessions.db"),
          };
        }
        if (existsSync(join(root, "sessions"))) {
          return {
            harness: "devin",
            displayName: "Devin",
            detected: true,
            dataDir: join(root, "sessions"),
          };
        }
      }
      if (existsSync(configDir)) {
        return { harness: "devin", displayName: "Devin", detected: true, dataDir: configDir };
      }
      const bin = findBinary("devin", ctx);
      if (bin) {
        return { harness: "devin", displayName: "Devin", detected: true, dataDir: bin };
      }
      return { harness: "devin", displayName: "Devin", detected: false, dataDir: null };
    },

    async listSessions(filter?: ListSessionsFilter): Promise<RawHarnessSessionSummary[]> {
      const summaries: RawHarnessSessionSummary[] = [];
      for (const s of loadAllSessions()) {
        if (filter?.projectPath && !pathsMatchProject(s.cwd, filter.projectPath)) continue;
        summaries.push({
          harness: "devin",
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
        throw new Error(`Devin session "${conversationId}" not found.`);
      }
      return {
        meta: {
          title: matched.title,
          sourceHarness: "devin",
          sourceConversationId: matched.sessionId,
          codeCommitSha: null,
          codeBranch: null,
          tags: ["devin"],
          metadata: matched.modelsUsed.length > 0 ? { modelsUsed: matched.modelsUsed } : undefined,
          createdAt: matched.firstTimestamp,
          updatedAt: matched.lastTimestamp,
        },
        projectPath: matched.cwd,
        turns: matched.turns,
        artifacts: [],
        contextMarkdown: synthesizeMarkdownContext({
          harness: "devin",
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
        harness: "devin",
        displayName: "Devin",
        snapshot,
        options: restoreOpts,
        cliCommand: "devin",
      });
    },
  };
}
