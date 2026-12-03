import type { Database } from "bun:sqlite";
import { existsSync, readFileSync } from "node:fs";
import { join, resolve, sep } from "node:path";
import {
  type AppendTurnInput,
  type HistoricalSessionSnapshot,
  type ToolCall,
} from "@huma/core";
import { buildTurnsFromGenericRecords } from "../shared/message-parser.ts";
import {
  type AdapterRuntimeOptions,
  createHandoffRestore,
  deriveSessionTitle,
  findBinary,
  listSqliteColumns,
  listSqliteTables,
  normalizeTimestamp,
  normalizeUsage,
  pathsMatchProject,
  resolveAdapterEnv,
  resolveXdgConfigHome,
  resolveXdgDataHome,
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

interface ParsedOpenCodeSession {
  sessionId: string;
  cwd: string | null;
  title: string;
  parentId: string | null;
  turns: AppendTurnInput[];
  modelsUsed: string[];
  firstTimestamp: string;
  lastTimestamp: string;
}

interface RawV1MessageData {
  id?: string;
  sessionID?: string;
  role?: string;
  modelID?: string;
  modelId?: string;
  providerID?: string;
  providerId?: string;
  time?: { created?: number | string; completed?: number | string };
  path?: { cwd?: string; root?: string };
  tokens?: Record<string, unknown>;
}

interface RawV1PartData {
  id?: string;
  messageID?: string;
  sessionID?: string;
  type?: string;
  text?: string;
  tool?: string;
  callID?: string;
  state?: {
    status?: string;
    input?: unknown;
    output?: unknown;
    error?: string;
  };
  tokens?: Record<string, unknown>;
}

function formatOpenCodeModel(provider?: string, model?: string): string | null {
  const m = typeof model === "string" ? model.trim() : "";
  const p = typeof provider === "string" ? provider.trim() : "";
  if (!m) return null;
  return p && !m.includes("/") ? `${p}/${m}` : m;
}

function buildTurnsFromV1MessagesAndParts(
  messages: Array<{ id: string; timeCreated?: unknown; data: RawV1MessageData }>,
  partsByMsg: Map<string, RawV1PartData[]>,
  options?: ExportSessionOptions,
): {
  turns: AppendTurnInput[];
  firstUserText: string | null;
  modelsUsed: string[];
  inferredCwd: string | null;
} {
  const turns: AppendTurnInput[] = [];
  const modelsSet = new Set<string>();
  let firstUserText: string | null = null;
  let inferredCwd: string | null = null;
  let seq = 0;

  for (const msg of messages) {
    const role = msg.data.role;
    if (role !== "user" && role !== "assistant") continue;
    if (!inferredCwd) {
      inferredCwd = msg.data.path?.cwd ?? msg.data.path?.root ?? null;
    }

    const parts = partsByMsg.get(msg.id) ?? [];
    const textParts: string[] = [];
    const thinkingParts: string[] = [];
    const toolCalls: ToolCall[] = [];
    let stepFinishTokens: Record<string, unknown> | undefined;

    for (const part of parts) {
      if (part.type === "text" && typeof part.text === "string" && part.text.trim()) {
        textParts.push(part.text.trim());
      } else if (part.type === "reasoning" && typeof part.text === "string" && part.text.trim()) {
        thinkingParts.push(part.text.trim());
      } else if (part.type === "tool" && typeof part.tool === "string" && part.tool.trim()) {
        const out = part.state?.output;
        const err =
          typeof part.state?.error === "string" && part.state.error
            ? part.state.error
            : part.state?.status === "error" && typeof out === "string"
              ? out
              : null;
        toolCalls.push({
          id: typeof part.callID === "string" ? part.callID : undefined,
          name: part.tool.trim(),
          arguments: part.state?.input,
          output: out,
          error: err,
        });
        if (options?.includeToolResults && typeof out === "string" && out.trim()) {
          textParts.push(out.trim());
        }
      } else if (part.type === "step-finish" && part.tokens) {
        stepFinishTokens = part.tokens;
      }
    }

    const content = textParts.join("\n\n").trim();
    const thinking = thinkingParts.length > 0 ? thinkingParts.join("\n\n") : null;
    if (!content && !thinking && toolCalls.length === 0) continue;

    if (role === "user" && !firstUserText && content) {
      firstUserText = content;
    }

    const model =
      role === "assistant"
        ? formatOpenCodeModel(
            msg.data.providerID ?? msg.data.providerId,
            msg.data.modelID ?? msg.data.modelId,
          )
        : null;
    if (model) modelsSet.add(model);

    const usage =
      role === "assistant"
        ? normalizeUsage(msg.data.tokens ?? stepFinishTokens)
        : undefined;
    const ts =
      normalizeTimestamp(msg.data.time?.created ?? msg.timeCreated) ?? new Date().toISOString();
    const isToolOnly = !content && toolCalls.length > 0;

    seq += 1;
    turns.push({
      sequence: seq,
      role,
      type: isToolOnly ? "tool_call" : "message",
      sourceHarness: "opencode",
      createdAt: ts,
      model,
      content:
        content ||
        (toolCalls.length > 0
          ? `[Tool calls: ${toolCalls.map((t) => t.name).join(", ")}]`
          : "[Thinking]"),
      thinking,
      toolCalls: toolCalls.length > 0 ? toolCalls : undefined,
      usage,
    });
  }

  return {
    turns,
    firstUserText,
    modelsUsed: Array.from(modelsSet).sort(),
    inferredCwd,
  };
}

function readOpenCodeDbV1(db: Database, options?: ExportSessionOptions): ParsedOpenCodeSession[] {
  const tables = listSqliteTables(db);
  if (!tables.has("session") || !tables.has("message")) return [];

  const sessCols = listSqliteColumns(db, "session");
  const msgCols = listSqliteColumns(db, "message");
  const hasPart = tables.has("part");
  const partCols = hasPart ? listSqliteColumns(db, "part") : new Set<string>();

  const col = (set: Set<string>, name: string, fallback = "NULL") =>
    set.has(name) ? name : `${fallback} AS ${name}`;

  const sessionRows = db
    .query<
      {
        id: string;
        directory: string | null;
        title: string | null;
        parent_id: string | null;
        time_created: number | string | null;
        time_updated: number | string | null;
      },
      []
    >(
      `SELECT id, ${col(sessCols, "directory")}, ${col(sessCols, "title")}, ${col(sessCols, "parent_id")},
        ${col(sessCols, "time_created")}, ${col(sessCols, "time_updated")}
       FROM session`,
    )
    .all();

  const results: ParsedOpenCodeSession[] = [];
  for (const row of sessionRows) {
    const orderExpr = msgCols.has("time_created") ? "time_created ASC, id ASC" : "id ASC";
    const msgRows = db
      .query<{ id: string; time_created: number | string | null; data: string | null }, [string]>(
        `SELECT id, ${col(msgCols, "time_created")}, ${col(msgCols, "data")}
         FROM message WHERE session_id = ? ORDER BY ${orderExpr}`,
      )
      .all(row.id);

    const parsedMsgs: Array<{ id: string; timeCreated?: unknown; data: RawV1MessageData }> = [];
    for (const m of msgRows) {
      if (!m.data) continue;
      try {
        parsedMsgs.push({
          id: m.id,
          timeCreated: m.time_created,
          data: JSON.parse(m.data) as RawV1MessageData,
        });
      } catch {
        // ignore malformed row
      }
    }

    const partsByMsg = new Map<string, RawV1PartData[]>();
    if (hasPart && partCols.has("message_id") && partCols.has("data")) {
      const partOrder = partCols.has("time_created") ? "time_created ASC, id ASC" : "id ASC";
      const whereClause = partCols.has("session_id")
        ? "WHERE session_id = ?"
        : "WHERE message_id IN (SELECT id FROM message WHERE session_id = ?)";
      const partRows = db
        .query<{ message_id: string; data: string | null }, [string]>(
          `SELECT message_id, data FROM part ${whereClause} ORDER BY ${partOrder}`,
        )
        .all(row.id);
      for (const p of partRows) {
        if (!p.data) continue;
        try {
          const list = partsByMsg.get(p.message_id) ?? [];
          list.push(JSON.parse(p.data) as RawV1PartData);
          partsByMsg.set(p.message_id, list);
        } catch {
          // ignore
        }
      }
    }

    const built = buildTurnsFromV1MessagesAndParts(parsedMsgs, partsByMsg, options);
    const nowIso = new Date().toISOString();
    const firstTs = normalizeTimestamp(row.time_created) ?? built.turns[0]?.createdAt ?? nowIso;
    const lastTs =
      normalizeTimestamp(row.time_updated) ??
      built.turns[built.turns.length - 1]?.createdAt ??
      firstTs;

    results.push({
      sessionId: row.id,
      cwd: (row.directory && row.directory.trim()) || built.inferredCwd,
      title: deriveSessionTitle([row.title, built.firstUserText], "OpenCode", row.id),
      parentId: row.parent_id && row.parent_id.trim() ? row.parent_id.trim() : null,
      turns: built.turns,
      modelsUsed: built.modelsUsed,
      firstTimestamp: firstTs,
      lastTimestamp: lastTs,
    });
  }
  return results;
}

function readOpenCodeDbV2(db: Database, options?: ExportSessionOptions): ParsedOpenCodeSession[] {
  const tables = listSqliteTables(db);
  if (!tables.has("session_v2") || !tables.has("session_message")) return [];

  const sessCols = listSqliteColumns(db, "session_v2");
  const msgCols = listSqliteColumns(db, "session_message");
  const pick = (set: Set<string>, candidates: string[], alias: string) => {
    for (const c of candidates) {
      if (set.has(c)) return `${c} AS ${alias}`;
    }
    return `NULL AS ${alias}`;
  };

  const sessionRows = db
    .query<
      {
        id: string;
        cwd: string | null;
        title: string | null;
        parent_id: string | null;
        created_at: number | string | null;
        updated_at: number | string | null;
      },
      []
    >(
      `SELECT id,
        ${pick(sessCols, ["directory", "cwd", "workspace_path"], "cwd")},
        ${pick(sessCols, ["title", "name"], "title")},
        ${pick(sessCols, ["parent_id", "parent_session_id"], "parent_id")},
        ${pick(sessCols, ["time_created", "created_at"], "created_at")},
        ${pick(sessCols, ["time_updated", "updated_at"], "updated_at")}
       FROM session_v2`,
    )
    .all();

  const orderCol = msgCols.has("seq")
    ? "seq ASC, id ASC"
    : msgCols.has("time_created")
      ? "time_created ASC, id ASC"
      : msgCols.has("created_at")
        ? "created_at ASC, id ASC"
        : "rowid ASC";

  const results: ParsedOpenCodeSession[] = [];
  for (const row of sessionRows) {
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
          ${pick(msgCols, ["role"], "role")},
          ${pick(msgCols, ["content", "text", "parts"], "content")},
          ${pick(msgCols, ["data", "payload", "metadata"], "data")},
          ${pick(msgCols, ["model", "model_id"], "model")},
          ${pick(msgCols, ["time_created", "created_at", "timestamp"], "created_at")}
         FROM session_message WHERE session_id = ? ORDER BY ${orderCol}`,
      )
      .all(row.id);

    const genericRecords: Array<Record<string, unknown>> = [];
    for (const m of msgRows) {
      let rec: Record<string, unknown> = {};
      if (m.data) {
        try {
          const parsed = JSON.parse(m.data);
          if (parsed && typeof parsed === "object") {
            rec = { ...(parsed as Record<string, unknown>) };
          }
        } catch {
          // ignore
        }
      }
      if (!rec.role && m.role) rec.role = m.role;
      if (rec.content === undefined && m.content !== null) {
        try {
          const parsedContent = JSON.parse(m.content);
          rec.content =
            Array.isArray(parsedContent) || (parsedContent && typeof parsedContent === "object")
              ? parsedContent
              : m.content;
        } catch {
          rec.content = m.content;
        }
      }
      if (!rec.model && m.model) rec.model = m.model;
      if (!rec.timestamp && !rec.createdAt && m.created_at !== null) {
        rec.timestamp = m.created_at;
      }
      genericRecords.push(rec);
    }

    const built = buildTurnsFromGenericRecords("opencode", genericRecords, options);
    const nowIso = new Date().toISOString();
    const firstTs = normalizeTimestamp(row.created_at) ?? built.firstTimestamp ?? nowIso;
    const lastTs = normalizeTimestamp(row.updated_at) ?? built.lastTimestamp ?? firstTs;

    results.push({
      sessionId: row.id,
      cwd: row.cwd && row.cwd.trim() ? row.cwd.trim() : null,
      title: deriveSessionTitle([row.title, built.firstUserText], "OpenCode", row.id),
      parentId: row.parent_id && row.parent_id.trim() ? row.parent_id.trim() : null,
      turns: built.turns,
      modelsUsed: built.modelsUsed,
      firstTimestamp: firstTs,
      lastTimestamp: lastTs,
    });
  }
  return results;
}

function resolveSafeChildDir(rootDir: string, rawId: string): string | null {
  const id = rawId.trim();
  if (
    !id ||
    id === "." ||
    id === ".." ||
    id.includes("/") ||
    id.includes("\\") ||
    id.includes("..") ||
    id.includes("\0")
  ) {
    return null;
  }
  const absRoot = resolve(rootDir);
  const absTarget = resolve(absRoot, id);
  if (absTarget === absRoot || !absTarget.startsWith(`${absRoot}${sep}`)) {
    return null;
  }
  return absTarget;
}

function readLegacyOpenCodeStorage(
  storageDir: string,
  options?: ExportSessionOptions,
): ParsedOpenCodeSession[] {
  const sessionDir = join(storageDir, "session");
  if (!existsSync(sessionDir)) return [];

  const sessionFiles = walkFiles(sessionDir, (_abs, name) => name.endsWith(".json"), 5);
  const messageRoot = join(storageDir, "message");
  const partRoot = join(storageDir, "part");
  const results: ParsedOpenCodeSession[] = [];

  for (const sFile of sessionFiles) {
    let sessObj: Record<string, unknown>;
    try {
      const parsed = JSON.parse(readFileSync(sFile, "utf-8"));
      if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) continue;
      sessObj = parsed as Record<string, unknown>;
    } catch {
      continue;
    }
    const sessionId = typeof sessObj.id === "string" && sessObj.id.trim() ? sessObj.id.trim() : null;
    if (!sessionId) continue;

    const msgDir = resolveSafeChildDir(messageRoot, sessionId);
    if (!msgDir) continue;
    const msgFiles = existsSync(msgDir)
      ? walkFiles(msgDir, (_abs, name) => name.endsWith(".json"), 3)
      : [];

    const parsedMsgs: Array<{ id: string; timeCreated?: unknown; data: RawV1MessageData }> = [];
    for (const mFile of msgFiles) {
      try {
        const parsedMsg = JSON.parse(readFileSync(mFile, "utf-8"));
        if (!parsedMsg || typeof parsedMsg !== "object" || Array.isArray(parsedMsg)) continue;
        const mObj = parsedMsg as RawV1MessageData;
        if (typeof mObj.id === "string" && resolveSafeChildDir(partRoot, mObj.id)) {
          parsedMsgs.push({ id: mObj.id.trim(), timeCreated: mObj.time?.created, data: mObj });
        }
      } catch {
        // ignore
      }
    }
    parsedMsgs.sort((a, b) => {
      const ta = normalizeTimestamp(a.timeCreated) ?? "";
      const tb = normalizeTimestamp(b.timeCreated) ?? "";
      return ta.localeCompare(tb) || a.id.localeCompare(b.id);
    });

    const partsByMsg = new Map<string, RawV1PartData[]>();
    for (const m of parsedMsgs) {
      const pDir = resolveSafeChildDir(partRoot, m.id);
      if (!pDir || !existsSync(pDir)) continue;
      const pFiles = walkFiles(pDir, (_abs, name) => name.endsWith(".json"), 2).sort();
      const parts: RawV1PartData[] = [];
      for (const pFile of pFiles) {
        try {
          const parsedPart = JSON.parse(readFileSync(pFile, "utf-8"));
          if (parsedPart && typeof parsedPart === "object" && !Array.isArray(parsedPart)) {
            parts.push(parsedPart as RawV1PartData);
          }
        } catch {
          // ignore
        }
      }
      partsByMsg.set(m.id, parts);
    }

    const built = buildTurnsFromV1MessagesAndParts(parsedMsgs, partsByMsg, options);
    const timeObj = sessObj.time && typeof sessObj.time === "object"
      ? (sessObj.time as Record<string, unknown>)
      : {};
    const mtimeIso = safeStatMtimeIso(sFile);
    const firstTs = normalizeTimestamp(timeObj.created) ?? built.turns[0]?.createdAt ?? mtimeIso;
    const lastTs =
      normalizeTimestamp(timeObj.updated) ??
      built.turns[built.turns.length - 1]?.createdAt ??
      mtimeIso;

    const dirStr =
      typeof sessObj.directory === "string" && sessObj.directory.trim()
        ? sessObj.directory.trim()
        : built.inferredCwd;
    const titleStr = typeof sessObj.title === "string" ? sessObj.title : null;
    const parentId =
      typeof sessObj.parentID === "string" && sessObj.parentID.trim()
        ? sessObj.parentID.trim()
        : null;

    results.push({
      sessionId,
      cwd: dirStr,
      title: deriveSessionTitle([titleStr, built.firstUserText], "OpenCode", sessionId),
      parentId,
      turns: built.turns,
      modelsUsed: built.modelsUsed,
      firstTimestamp: firstTs,
      lastTimestamp: lastTs,
    });
  }

  return results;
}

export function createOpenCodeAdapter(options?: AdapterRuntimeOptions): HarnessAdapter {
  const ctx = resolveAdapterEnv(options);
  const dataDir = join(resolveXdgDataHome(ctx), "opencode");
  const dbPath = join(dataDir, "opencode.db");
  const storageDir = join(dataDir, "storage");
  const configDir = ctx.env.OPENCODE_CONFIG_DIR?.trim()
    ? resolve(ctx.env.OPENCODE_CONFIG_DIR.trim())
    : join(resolveXdgConfigHome(ctx), "opencode");

  const loadAllSessions = (exportOpts?: ExportSessionOptions): ParsedOpenCodeSession[] => {
    const byId = new Map<string, ParsedOpenCodeSession>();

    const merge = (list: ParsedOpenCodeSession[]) => {
      for (const item of list) {
        const prev = byId.get(item.sessionId);
        if (!prev || item.turns.length > prev.turns.length) {
          byId.set(item.sessionId, item);
        }
      }
    };

    if (existsSync(dbPath)) {
      const dbSessions = withReadonlySqlite(
        dbPath,
        (db) => [...readOpenCodeDbV1(db, exportOpts), ...readOpenCodeDbV2(db, exportOpts)],
        [] as ParsedOpenCodeSession[],
      );
      merge(dbSessions);
    }

    if (existsSync(join(storageDir, "session"))) {
      merge(readLegacyOpenCodeStorage(storageDir, exportOpts));
    }

    return Array.from(byId.values());
  };

  return {
    id: "opencode",
    displayName: "OpenCode",

    async detect(): Promise<HarnessDetectionResult> {
      if (existsSync(dbPath)) {
        return { harness: "opencode", displayName: "OpenCode", detected: true, dataDir: dbPath };
      }
      if (existsSync(join(storageDir, "session"))) {
        return { harness: "opencode", displayName: "OpenCode", detected: true, dataDir: storageDir };
      }
      if (existsSync(configDir)) {
        return { harness: "opencode", displayName: "OpenCode", detected: true, dataDir: configDir };
      }
      const bin = findBinary("opencode", ctx);
      if (bin) {
        return { harness: "opencode", displayName: "OpenCode", detected: true, dataDir: bin };
      }
      return { harness: "opencode", displayName: "OpenCode", detected: false, dataDir: null };
    },

    async listSessions(filter?: ListSessionsFilter): Promise<RawHarnessSessionSummary[]> {
      const sessions = loadAllSessions();
      const summaries: RawHarnessSessionSummary[] = [];

      for (const s of sessions) {
        if (!filter?.includeSubagents && s.parentId) continue;
        if (s.turns.length === 0) continue;
        if (filter?.projectPath && !pathsMatchProject(s.cwd, filter.projectPath)) continue;

        summaries.push({
          harness: "opencode",
          conversationId: s.sessionId,
          title: s.title,
          projectPath: s.cwd,
          workspacePaths: s.cwd ? [s.cwd] : [],
          updatedAt: s.lastTimestamp,
          stepCount: s.turns.length,
          parentConversationId: s.parentId,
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
        throw new Error(`OpenCode session "${conversationId}" not found.`);
      }
      return {
        meta: {
          title: matched.title,
          sourceHarness: "opencode",
          sourceConversationId: matched.sessionId,
          codeCommitSha: null,
          codeBranch: null,
          tags: ["opencode"],
          metadata: matched.modelsUsed.length > 0 ? { modelsUsed: matched.modelsUsed } : undefined,
          createdAt: matched.firstTimestamp,
          updatedAt: matched.lastTimestamp,
        },
        projectPath: matched.cwd,
        turns: matched.turns,
        artifacts: [],
        contextMarkdown: synthesizeMarkdownContext({
          harness: "opencode",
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
        harness: "opencode",
        displayName: "OpenCode",
        snapshot,
        options: restoreOpts,
        cliCommand: "opencode",
      });
    },
  };
}
