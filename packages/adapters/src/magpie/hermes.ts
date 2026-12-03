import { existsSync, readdirSync } from "node:fs";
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

interface ParsedHermesSession {
  sessionId: string;
  cwd: string | null;
  title: string;
  turns: AppendTurnInput[];
  modelsUsed: string[];
  firstTimestamp: string;
  lastTimestamp: string;
}

function readHermesStateDb(
  dbPath: string,
  profilePrefix: string | null,
  options?: ExportSessionOptions,
): ParsedHermesSession[] {
  return withReadonlySqlite(
    dbPath,
    (db) => {
      const tables = listSqliteTables(db);
      if (!tables.has("sessions") || !tables.has("messages")) return [];

      const sessCols = listSqliteColumns(db, "sessions");
      const msgCols = listSqliteColumns(db, "messages");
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
            started_at: number | string | null;
            ended_at: number | string | null;
          },
          []
        >(
          `SELECT
            ${pick(sessCols, ["id", "session_id"], "id")},
            ${pick(sessCols, ["title", "name", "summary"], "title")},
            ${pick(sessCols, ["cwd", "working_dir", "workspace_path", "project_path"], "cwd")},
            ${pick(sessCols, ["model", "model_name"], "model")},
            ${pick(sessCols, ["started_at", "created_at", "timestamp"], "started_at")},
            ${pick(sessCols, ["ended_at", "updated_at", "last_active_at"], "ended_at")}
           FROM sessions`,
        )
        .all();

      const msgOrder = msgCols.has("timestamp")
        ? "timestamp ASC, rowid ASC"
        : msgCols.has("created_at")
          ? "created_at ASC, rowid ASC"
          : "rowid ASC";
      const fkCol = msgCols.has("session_id") ? "session_id" : "conversation_id";
      if (!msgCols.has(fkCol)) return [];

      const results: ParsedHermesSession[] = [];
      for (const row of sessRows) {
        if (!row.id) continue;
        const rawMsgs = db
          .query<
            {
              role: string | null;
              content: string | null;
              reasoning: string | null;
              tool_calls: string | null;
              model: string | null;
              timestamp: number | string | null;
            },
            [string]
          >(
            `SELECT
              ${pick(msgCols, ["role", "sender"], "role")},
              ${pick(msgCols, ["content", "text", "body"], "content")},
              ${pick(msgCols, ["reasoning", "thinking"], "reasoning")},
              ${pick(msgCols, ["tool_calls", "toolCalls"], "tool_calls")},
              ${pick(msgCols, ["model"], "model")},
              ${pick(msgCols, ["timestamp", "created_at"], "timestamp")}
             FROM messages WHERE ${fkCol} = ? ORDER BY ${msgOrder}`,
          )
          .all(row.id);

        const records: Array<Record<string, unknown>> = rawMsgs.map((m) => {
          let contentVal: unknown = m.content;
          if (typeof m.content === "string" && (m.content.startsWith("[") || m.content.startsWith("{"))) {
            try {
              const parsed = JSON.parse(m.content);
              if (Array.isArray(parsed)) contentVal = parsed;
            } catch {
              // keep plain string
            }
          }
          return {
            role: m.role,
            content: contentVal,
            reasoning: m.reasoning,
            tool_calls: m.tool_calls,
            model: m.model ?? row.model,
            timestamp: m.timestamp,
          };
        });

        const built = buildTurnsFromGenericRecords("hermes", records, options);
        const modelsUsed = Array.from(
          new Set([...built.modelsUsed, ...(row.model?.trim() ? [row.model.trim()] : [])]),
        ).sort();
        const nowIso = new Date().toISOString();
        const firstTs = normalizeTimestamp(row.started_at) ?? built.firstTimestamp ?? nowIso;
        const lastTs = normalizeTimestamp(row.ended_at) ?? built.lastTimestamp ?? firstTs;
        const fullId = profilePrefix ? `${profilePrefix}:${row.id}` : row.id;

        results.push({
          sessionId: fullId,
          cwd: row.cwd && row.cwd.trim() ? row.cwd.trim() : null,
          title: deriveSessionTitle([row.title, built.firstUserText], "Hermes Agent", row.id),
          turns: built.turns,
          modelsUsed,
          firstTimestamp: firstTs,
          lastTimestamp: lastTs,
        });
      }
      return results;
    },
    [],
  );
}

export function createHermesAdapter(options?: AdapterRuntimeOptions): HarnessAdapter {
  const ctx = resolveAdapterEnv(options);
  const hermesHome = ctx.env.HERMES_HOME?.trim()
    ? resolve(ctx.env.HERMES_HOME.trim())
    : ctx.platform === "win32" && ctx.env.LOCALAPPDATA?.trim()
      ? join(resolve(ctx.env.LOCALAPPDATA.trim()), "hermes")
      : join(ctx.homeDir, ".hermes");

  const listStateDbs = (): Array<{ path: string; profile: string | null }> => {
    const dbs: Array<{ path: string; profile: string | null }> = [];
    const mainDb = join(hermesHome, "state.db");
    if (existsSync(mainDb)) {
      dbs.push({ path: mainDb, profile: null });
    }
    const profilesDir = join(hermesHome, "profiles");
    if (existsSync(profilesDir)) {
      try {
        for (const entry of readdirSync(profilesDir, { withFileTypes: true })) {
          if (!entry.isDirectory()) continue;
          const profileDb = join(profilesDir, entry.name, "state.db");
          if (existsSync(profileDb)) {
            dbs.push({ path: profileDb, profile: entry.name });
          }
        }
      } catch {
        // ignore
      }
    }
    return dbs;
  };

  const loadAllSessions = (exportOpts?: ExportSessionOptions): ParsedHermesSession[] =>
    listStateDbs().flatMap(({ path, profile }) => readHermesStateDb(path, profile, exportOpts));

  return {
    id: "hermes",
    displayName: "Hermes Agent",

    async detect(): Promise<HarnessDetectionResult> {
      const mainDb = join(hermesHome, "state.db");
      if (existsSync(mainDb)) {
        return { harness: "hermes", displayName: "Hermes Agent", detected: true, dataDir: mainDb };
      }
      if (existsSync(hermesHome)) {
        return {
          harness: "hermes",
          displayName: "Hermes Agent",
          detected: true,
          dataDir: hermesHome,
        };
      }
      const bin = findBinary("hermes", ctx);
      if (bin) {
        return { harness: "hermes", displayName: "Hermes Agent", detected: true, dataDir: bin };
      }
      return { harness: "hermes", displayName: "Hermes Agent", detected: false, dataDir: null };
    },

    async listSessions(filter?: ListSessionsFilter): Promise<RawHarnessSessionSummary[]> {
      const summaries: RawHarnessSessionSummary[] = [];
      for (const s of loadAllSessions()) {
        if (s.turns.length === 0) continue;
        if (filter?.projectPath && !pathsMatchProject(s.cwd, filter.projectPath)) continue;
        summaries.push({
          harness: "hermes",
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
        throw new Error(`Hermes Agent session "${conversationId}" not found under ${hermesHome}.`);
      }
      return {
        meta: {
          title: matched.title,
          sourceHarness: "hermes",
          sourceConversationId: matched.sessionId,
          codeCommitSha: null,
          codeBranch: null,
          tags: ["hermes"],
          metadata: matched.modelsUsed.length > 0 ? { modelsUsed: matched.modelsUsed } : undefined,
          createdAt: matched.firstTimestamp,
          updatedAt: matched.lastTimestamp,
        },
        projectPath: matched.cwd,
        turns: matched.turns,
        artifacts: [],
        contextMarkdown: synthesizeMarkdownContext({
          harness: "hermes",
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
        harness: "hermes",
        displayName: "Hermes Agent",
        snapshot,
        options: restoreOpts,
        cliCommand: "hermes",
      });
    },
  };
}
