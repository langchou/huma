import { Database } from "bun:sqlite";
import {
  copyFileSync,
  existsSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  statSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { extractRawSummaryFromSummariesProto } from "./proto-wire.ts";

export interface AntigravitySummaryRow {
  conversationId: string;
  title: string;
  preview: string;
  stepCount: number;
  lastModifiedTime: string;
  workspacePaths: string[];
  status: string;
  projectId: string;
  parentConversationId: string;
  nestingDepth: number;
  source?: string;
  agentName?: string;
  lastUserInputTime?: string;
  lastUserInputStepIndex?: number;
  appDataDir?: string;
  groupId?: string;
}

interface RawDbRow {
  conversation_id: string;
  title?: string;
  preview?: string;
  step_count?: number;
  last_modified_time?: string;
  workspace_uris?: string;
  status?: string;
  source?: string;
  project_id?: string;
  agent_name?: string;
  parent_conversation_id?: string;
  nesting_depth?: number;
  last_user_input_time?: string;
  last_user_input_step_index?: number;
  app_data_dir?: string;
  group_id?: string;
}

export function normalizeSqliteTimestamp(raw: string | null | undefined): string {
  if (!raw || raw.trim().length === 0) {
    return new Date().toISOString();
  }
  const trimmed = raw.trim();
  // Convert "2026-12-01 03:01:08.859539+00:00" -> ISO-8601
  const isoCandidate = trimmed.includes("T") ? trimmed : trimmed.replace(" ", "T");
  const parsed = new Date(isoCandidate);
  if (!Number.isNaN(parsed.getTime())) {
    return parsed.toISOString();
  }
  return new Date().toISOString();
}

export function parseWorkspaceUris(raw: string | null | undefined): string[] {
  if (!raw || raw.trim().length === 0) {
    return [];
  }
  const trimmed = raw.trim();
  let uris: string[] = [];

  if (trimmed.startsWith("[")) {
    try {
      const parsed = JSON.parse(trimmed);
      if (Array.isArray(parsed)) {
        uris = parsed.filter((v): v is string => typeof v === "string");
      }
    } catch {
      uris = [];
    }
  } else {
    uris = [trimmed];
  }

  const paths: string[] = [];
  for (const uri of uris) {
    const cleaned = uri.trim();
    if (!cleaned) continue;
    if (cleaned.startsWith("file://")) {
      try {
        paths.push(fileURLToPath(cleaned));
      } catch {
        paths.push(decodeURIComponent(cleaned.slice("file://".length)));
      }
    } else {
      paths.push(cleaned);
    }
  }

  return Array.from(new Set(paths));
}

function withReadonlyOrSnapshotDb<T>(dbPath: string, fn: (db: Database) => T): T {
  try {
    const db = new Database(dbPath, { readonly: true });
    try {
      db.exec("PRAGMA busy_timeout = 2000;");
      return fn(db);
    } finally {
      db.close();
    }
  } catch {
    const snapshotDir = mkdtempSync(join(tmpdir(), "huma-agy-db-"));
    try {
      const dstDb = join(snapshotDir, "conversation_summaries.db");
      copyFileSync(dbPath, dstDb);
      for (const suffix of ["-wal", "-shm"]) {
        const srcSidecar = `${dbPath}${suffix}`;
        if (existsSync(srcSidecar)) {
          copyFileSync(srcSidecar, `${dstDb}${suffix}`);
        }
      }
      const db = new Database(dstDb);
      try {
        db.exec("PRAGMA busy_timeout = 2000;");
        return fn(db);
      } finally {
        db.close();
      }
    } finally {
      rmSync(snapshotDir, { recursive: true, force: true });
    }
  }
}

function querySummariesFromDb(db: Database): AntigravitySummaryRow[] {
  const tableInfo = db
    .query<{ name: string }, []>("PRAGMA table_info(conversation_summaries)")
    .all();
  const cols = new Set(tableInfo.map((c) => c.name));
  if (!cols.has("conversation_id")) {
    return [];
  }

  const wantedCols = [
    "conversation_id",
    "title",
    "preview",
    "step_count",
    "last_modified_time",
    "workspace_uris",
    "status",
    "source",
    "project_id",
    "agent_name",
    "parent_conversation_id",
    "nesting_depth",
    "last_user_input_time",
    "last_user_input_step_index",
    "app_data_dir",
    "group_id",
  ].filter((c) => cols.has(c));

  const orderBy = cols.has("last_modified_time") ? " ORDER BY last_modified_time DESC" : "";
  const rows = db
    .query<RawDbRow, []>(`SELECT ${wantedCols.join(", ")} FROM conversation_summaries${orderBy}`)
    .all();

  return rows.map((row) => ({
    conversationId: row.conversation_id,
    title: row.title ?? "",
    preview: row.preview ?? "",
    stepCount: Number(row.step_count ?? 0),
    lastModifiedTime: normalizeSqliteTimestamp(row.last_modified_time),
    workspacePaths: parseWorkspaceUris(row.workspace_uris),
    status: row.status ?? "",
    projectId: row.project_id ?? "",
    parentConversationId: row.parent_conversation_id ?? "",
    nestingDepth: Number(row.nesting_depth ?? 0),
    ...(row.source !== undefined ? { source: row.source ?? "" } : {}),
    ...(row.agent_name !== undefined ? { agentName: row.agent_name ?? "" } : {}),
    ...(row.last_user_input_time !== undefined
      ? { lastUserInputTime: normalizeSqliteTimestamp(row.last_user_input_time) }
      : {}),
    ...(row.last_user_input_step_index !== undefined && row.last_user_input_step_index !== null
      ? { lastUserInputStepIndex: Number(row.last_user_input_step_index) }
      : {}),
    ...(row.app_data_dir !== undefined ? { appDataDir: row.app_data_dir ?? "" } : {}),
    ...(row.group_id !== undefined ? { groupId: row.group_id ?? "" } : {}),
  }));
}

/**
 * Safely reads `conversation_summaries.db` in strict read-only mode.
 * Supports both legacy 12-column and modern 21-column Antigravity 2.36 schemas.
 * If SQLite reports lock/WAL contention, falls back to a temporary snapshot copy.
 */
export function readAntigravitySummaries(antigravityDir: string): AntigravitySummaryRow[] {
  const dbPath = join(antigravityDir, "conversation_summaries.db");
  if (!existsSync(dbPath)) {
    return [];
  }
  try {
    return withReadonlyOrSnapshotDb(dbPath, querySummariesFromDb);
  } catch {
    return [];
  }
}

/**
 * Safely extracts the raw `CascadeTrajectorySummary` protobuf blob for `conversationId`
 * from `conversation_summaries.db` (`raw_summary` column), falling back to
 * `agyhub_summaries_proto.pb` / `jetbox_summaries_proto.pb`.
 */
export function readConversationRawSummaryBlob(
  baseDir: string,
  conversationId: string,
): Uint8Array | null {
  const dbPath = join(baseDir, "conversation_summaries.db");
  if (existsSync(dbPath)) {
    try {
      const fromDb = withReadonlyOrSnapshotDb(dbPath, (db) => {
        const cols = new Set(
          db
            .query<{ name: string }, []>("PRAGMA table_info(conversation_summaries)")
            .all()
            .map((c) => c.name),
        );
        if (!cols.has("raw_summary")) {
          return null;
        }
        const row = db
          .query<{ raw_summary: Uint8Array | null }, [string]>(
            "SELECT raw_summary FROM conversation_summaries WHERE conversation_id = ?",
          )
          .get(conversationId);
        if (row?.raw_summary && row.raw_summary.byteLength > 0) {
          return new Uint8Array(row.raw_summary);
        }
        return null;
      });
      if (fromDb) {
        return fromDb;
      }
    } catch {
      // Fall through to summaries proto file
    }
  }

  for (const protoFilename of ["agyhub_summaries_proto.pb", "jetbox_summaries_proto.pb"]) {
    const protoPath = join(baseDir, protoFilename);
    if (!existsSync(protoPath)) {
      continue;
    }
    try {
      const extracted = extractRawSummaryFromSummariesProto(
        new Uint8Array(readFileSync(protoPath)),
        conversationId,
      );
      if (extracted && extracted.byteLength > 0) {
        return extracted;
      }
    } catch {
      // Ignore malformed proto file
    }
  }

  return null;
}

/**
 * Lists conversation IDs directly present in `~/.gemini/antigravity/brain/`.
 */
export function listBrainConversationDirs(antigravityDir: string): Array<{
  conversationId: string;
  dirPath: string;
  transcriptPath: string | null;
  mtimeIso: string;
}> {
  const brainDir = join(antigravityDir, "brain");
  if (!existsSync(brainDir)) {
    return [];
  }

  const results: Array<{
    conversationId: string;
    dirPath: string;
    transcriptPath: string | null;
    mtimeIso: string;
  }> = [];

  for (const entry of readdirSync(brainDir, { withFileTypes: true })) {
    if (!entry.isDirectory() || entry.name.startsWith(".")) {
      continue;
    }
    const dirPath = join(brainDir, entry.name);
    const transcriptCandidates = [
      join(dirPath, ".system_generated", "logs", "transcript.jsonl"),
      join(dirPath, ".system_generated", "logs", "transcript_full.jsonl"),
      join(dirPath, "transcript_full.jsonl"),
      join(dirPath, "transcript.jsonl"),
    ];
    const matchedTranscript = transcriptCandidates.find((p) => existsSync(p)) ?? null;
    const statTarget = matchedTranscript ?? dirPath;
    const mtimeIso = statSync(statTarget).mtime.toISOString();

    results.push({
      conversationId: entry.name,
      dirPath,
      transcriptPath: matchedTranscript,
      mtimeIso,
    });
  }

  return results.sort((a, b) => b.mtimeIso.localeCompare(a.mtimeIso));
}
