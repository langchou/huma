import { Database } from "bun:sqlite";
import { copyFileSync, existsSync, mkdtempSync, readdirSync, rmSync, statSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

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
}

interface RawDbRow {
  conversation_id: string;
  title: string;
  preview: string;
  step_count: number;
  last_modified_time: string;
  workspace_uris: string;
  status: string;
  project_id: string;
  parent_conversation_id: string;
  nesting_depth: number;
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

function querySummariesFromFile(dbPath: string, readonly = true): AntigravitySummaryRow[] {
  const db = new Database(dbPath, readonly ? { readonly: true } : undefined);
  try {
    db.exec("PRAGMA busy_timeout = 2000;");
    const rows = db
      .query<RawDbRow, []>(
        `SELECT
          conversation_id,
          title,
          preview,
          step_count,
          last_modified_time,
          workspace_uris,
          status,
          project_id,
          parent_conversation_id,
          nesting_depth
        FROM conversation_summaries
        ORDER BY last_modified_time DESC`,
      )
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
    }));
  } finally {
    db.close();
  }
}

/**
 * Safely reads `conversation_summaries.db` in strict read-only mode.
 * If SQLite reports lock/WAL contention, falls back to a temporary snapshot copy.
 */
export function readAntigravitySummaries(antigravityDir: string): AntigravitySummaryRow[] {
  const dbPath = join(antigravityDir, "conversation_summaries.db");
  if (!existsSync(dbPath)) {
    return [];
  }

  try {
    return querySummariesFromFile(dbPath);
  } catch {
    // Fallback: copy DB + WAL/SHM to isolated temp directory and read snapshot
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
      return querySummariesFromFile(dstDb, false);
    } catch {
      return [];
    } finally {
      rmSync(snapshotDir, { recursive: true, force: true });
    }
  }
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
    const transcriptCandidate = join(dirPath, ".system_generated", "logs", "transcript.jsonl");
    const hasTranscript = existsSync(transcriptCandidate);
    const statTarget = hasTranscript ? transcriptCandidate : dirPath;
    const mtimeIso = statSync(statTarget).mtime.toISOString();

    results.push({
      conversationId: entry.name,
      dirPath,
      transcriptPath: hasTranscript ? transcriptCandidate : null,
      mtimeIso,
    });
  }

  return results.sort((a, b) => b.mtimeIso.localeCompare(a.mtimeIso));
}
