import { Database } from "bun:sqlite";
import {
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  renameSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, posix, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import {
  type HistoricalSessionSnapshot,
  materializeHandoffBundle,
} from "@huma/core";
import type {
  ExportedArtifact,
  RestoreSessionOptions,
  RestoreSessionResult,
} from "../types.ts";
import type { AntigravitySummaryRow } from "./summary-db.ts";

export const ANTIGRAVITY_NATIVE_PREFIX = ".huma-native/antigravity";
export const ANTIGRAVITY_NATIVE_DB_KEY = `${ANTIGRAVITY_NATIVE_PREFIX}/conversation.db`;
export const ANTIGRAVITY_NATIVE_PB_KEY = `${ANTIGRAVITY_NATIVE_PREFIX}/conversation.pb`;
export const ANTIGRAVITY_NATIVE_SUMMARY_KEY = `${ANTIGRAVITY_NATIVE_PREFIX}/summary.json`;
export const ANTIGRAVITY_NATIVE_TRANSCRIPT_KEY = `${ANTIGRAVITY_NATIVE_PREFIX}/transcript.jsonl`;
export const ANTIGRAVITY_NATIVE_TRANSCRIPT_FULL_KEY = `${ANTIGRAVITY_NATIVE_PREFIX}/transcript_full.jsonl`;

const CROSS_SURFACE_AGY_CLI_PREFIX = ".huma-native/agy-cli";
const CROSS_SURFACE_AGY_CLI_DB_KEY = `${CROSS_SURFACE_AGY_CLI_PREFIX}/conversation.db`;
const CROSS_SURFACE_AGY_CLI_PB_KEY = `${CROSS_SURFACE_AGY_CLI_PREFIX}/conversation.pb`;
const CROSS_SURFACE_AGY_CLI_SUMMARY_KEY = `${CROSS_SURFACE_AGY_CLI_PREFIX}/summary.json`;
const CROSS_SURFACE_AGY_CLI_TRANSCRIPT_KEY = `${CROSS_SURFACE_AGY_CLI_PREFIX}/transcript.jsonl`;
const CROSS_SURFACE_AGY_CLI_TRANSCRIPT_FULL_KEY = `${CROSS_SURFACE_AGY_CLI_PREFIX}/transcript_full.jsonl`;

const SAFE_CONVERSATION_ID_REGEX = /^[A-Za-z0-9][A-Za-z0-9._-]*$/;
const SQLITE_HEADER_MAGIC = new TextEncoder().encode("SQLite format 3\0");

function bytesEqual(a: Uint8Array, b: Uint8Array): boolean {
  if (a.byteLength !== b.byteLength) return false;
  for (let i = 0; i < a.byteLength; i += 1) {
    if (a[i] !== b[i]) return false;
  }
  return true;
}

function writeFileAtomic(targetPath: string, bytes: Uint8Array): void {
  mkdirSync(dirname(targetPath), { recursive: true });
  const tmpPath = `${targetPath}.huma-tmp-${process.pid}-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
  try {
    writeFileSync(tmpPath, bytes);
    renameSync(tmpPath, targetPath);
  } catch (err) {
    rmSync(tmpPath, { force: true });
    throw err;
  }
}

function formatSqliteTimestamp(iso: string): string {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) {
    return new Date().toISOString().replace("T", " ").replace("Z", "+00:00");
  }
  return d.toISOString().replace("T", " ").replace("Z", "+00:00");
}

function sanitizeAntigravityConversationId(rawId: string): string {
  const trimmed = rawId.trim();
  if (
    !trimmed ||
    trimmed === "." ||
    trimmed === ".." ||
    trimmed.includes("..") ||
    !SAFE_CONVERSATION_ID_REGEX.test(trimmed)
  ) {
    throw new Error(`Invalid Antigravity conversation ID: "${rawId}"`);
  }
  return trimmed;
}

export function isValidSqliteBytes(bytes: Uint8Array): boolean {
  if (bytes.byteLength < 100) {
    return false;
  }
  for (let i = 0; i < SQLITE_HEADER_MAGIC.byteLength; i += 1) {
    if (bytes[i] !== SQLITE_HEADER_MAGIC[i]) {
      return false;
    }
  }
  return true;
}

/**
 * Safely snapshots a live SQLite database (including uncommitted `-wal` / `-shm`
 * sidecar pages) in an isolated temporary directory without mutating or locking
 * the source directory, compacting it into a single self-contained clean SQLite
 * file via `VACUUM INTO` (with `PRAGMA wal_checkpoint(TRUNCATE)` +
 * `PRAGMA journal_mode = DELETE` fallback).
 */
export function snapshotSqliteConversationDb(sourceDbPath: string): Uint8Array {
  if (!existsSync(sourceDbPath) || !statSync(sourceDbPath).isFile()) {
    throw new Error(`SQLite conversation database not found at "${sourceDbPath}".`);
  }

  const snapshotDir = mkdtempSync(join(tmpdir(), "huma-sqlite-snap-"));
  try {
    const stagedDbPath = join(snapshotDir, "conversation.db");
    copyFileSync(sourceDbPath, stagedDbPath);
    for (const suffix of ["-wal", "-shm"]) {
      const srcSidecar = `${sourceDbPath}${suffix}`;
      if (existsSync(srcSidecar) && statSync(srcSidecar).isFile()) {
        copyFileSync(srcSidecar, `${stagedDbPath}${suffix}`);
      }
    }

    const cleanDbPath = join(snapshotDir, "clean.db");
    let outputPath = cleanDbPath;

    const db = new Database(stagedDbPath);
    try {
      db.exec("PRAGMA busy_timeout = 3000;");
      try {
        db.query("VACUUM INTO ?").run(cleanDbPath);
        outputPath = cleanDbPath;
      } catch {
        if (existsSync(cleanDbPath)) {
          rmSync(cleanDbPath, { force: true });
        }
        db.exec("PRAGMA wal_checkpoint(TRUNCATE);");
        db.exec("PRAGMA journal_mode = DELETE;");
        outputPath = stagedDbPath;
      }
    } finally {
      db.close();
    }

    if (!existsSync(outputPath)) {
      throw new Error(`SQLite snapshot output missing for "${sourceDbPath}".`);
    }

    const bytes = new Uint8Array(readFileSync(outputPath));
    if (!isValidSqliteBytes(bytes)) {
      throw new Error(
        `SQLite snapshot for "${sourceDbPath}" is empty or not a valid SQLite 3 database.`,
      );
    }

    const verifyDb = new Database(outputPath, { readonly: true });
    try {
      verifyDb.query("SELECT count(*) FROM sqlite_master").get();
    } finally {
      verifyDb.close();
    }

    return bytes;
  } finally {
    rmSync(snapshotDir, { recursive: true, force: true });
  }
}

export function trySnapshotSqliteConversationDb(sourceDbPath: string): Uint8Array | null {
  try {
    return snapshotSqliteConversationDb(sourceDbPath);
  } catch {
    return null;
  }
}

export function removeSqliteSidecars(dbPath: string): void {
  for (const suffix of ["-wal", "-shm"]) {
    rmSync(`${dbPath}${suffix}`, { force: true });
  }
}

export function sqliteDbContentEquals(
  existingDbPath: string,
  targetCleanBytes: Uint8Array,
): boolean {
  if (!existsSync(existingDbPath) || !statSync(existingDbPath).isFile()) {
    return false;
  }

  const walPath = `${existingDbPath}-wal`;
  const hasNonEmptyWal = existsSync(walPath) && statSync(walPath).size > 0;
  if (!hasNonEmptyWal) {
    const rawBytes = new Uint8Array(readFileSync(existingDbPath));
    if (bytesEqual(rawBytes, targetCleanBytes)) {
      return true;
    }
  }

  const existingClean = trySnapshotSqliteConversationDb(existingDbPath);
  return existingClean !== null && bytesEqual(existingClean, targetCleanBytes);
}

export function backupFileWithSidecars(
  baseDir: string,
  filePath: string,
  backupStem: string,
  extension: string,
): string | undefined {
  if (!existsSync(filePath) || !statSync(filePath).isFile()) {
    return undefined;
  }
  const backupsDir = join(baseDir, ".huma-backups");
  mkdirSync(backupsDir, { recursive: true });
  const stamp = new Date().toISOString().replace(/[:.]/g, "-");
  let backupPath = join(backupsDir, `${backupStem}.${stamp}${extension}`);
  if (existsSync(backupPath)) {
    backupPath = join(
      backupsDir,
      `${backupStem}.${stamp}-${Math.random().toString(36).slice(2, 8)}${extension}`,
    );
  }
  copyFileSync(filePath, backupPath);
  for (const suffix of ["-wal", "-shm"]) {
    const sidecar = `${filePath}${suffix}`;
    if (existsSync(sidecar) && statSync(sidecar).isFile()) {
      copyFileSync(sidecar, `${backupPath}${suffix}`);
    }
  }
  return backupPath;
}

/**
 * Captures the native Antigravity per-conversation SQLite `.db` (compacted cleanly
 * from WAL via isolated temp snapshot) or legacy binary `.pb`, along with summary
 * metadata and raw transcript logs into `.huma-native/antigravity/*` artifacts.
 *
 * Large `.db` / `.pb` files (>1 MiB) are automatically offloaded into Huma's
 * content-addressed Blob Store (`.huma-blob.json`) by `HumaRepository.writeArtifact`.
 */
export function collectAntigravityNativeMirror(
  antigravityDir: string,
  conversationId: string,
  dbRow?: AntigravitySummaryRow,
): ExportedArtifact[] {
  const safeId = sanitizeAntigravityConversationId(conversationId);
  const dbPath = join(antigravityDir, "conversations", `${safeId}.db`);
  const pbPath = join(antigravityDir, "conversations", `${safeId}.pb`);

  let primaryArtifact: ExportedArtifact | null = null;
  if (existsSync(dbPath)) {
    const cleanDbBytes = trySnapshotSqliteConversationDb(dbPath);
    if (cleanDbBytes) {
      primaryArtifact = {
        relativeName: ANTIGRAVITY_NATIVE_DB_KEY,
        content: cleanDbBytes,
        mimeType: "application/vnd.sqlite3",
      };
    }
  }

  if (!primaryArtifact && existsSync(pbPath)) {
    primaryArtifact = {
      relativeName: ANTIGRAVITY_NATIVE_PB_KEY,
      content: new Uint8Array(readFileSync(pbPath)),
      mimeType: "application/octet-stream",
    };
  }

  if (!primaryArtifact) {
    return [];
  }

  const mirrorArtifacts: ExportedArtifact[] = [primaryArtifact];

  if (dbRow) {
    mirrorArtifacts.push({
      relativeName: ANTIGRAVITY_NATIVE_SUMMARY_KEY,
      content: new TextEncoder().encode(`${JSON.stringify(dbRow, null, 2)}\n`),
      mimeType: "application/json",
    });
  }

  const logsDir = join(antigravityDir, "brain", safeId, ".system_generated", "logs");
  const transcriptPath = join(logsDir, "transcript.jsonl");
  if (existsSync(transcriptPath)) {
    mirrorArtifacts.push({
      relativeName: ANTIGRAVITY_NATIVE_TRANSCRIPT_KEY,
      content: new Uint8Array(readFileSync(transcriptPath)),
      mimeType: "application/x-ndjson",
    });
  }

  const transcriptFullPath = join(logsDir, "transcript_full.jsonl");
  if (existsSync(transcriptFullPath)) {
    mirrorArtifacts.push({
      relativeName: ANTIGRAVITY_NATIVE_TRANSCRIPT_FULL_KEY,
      content: new Uint8Array(readFileSync(transcriptFullPath)),
      mimeType: "application/x-ndjson",
    });
  }

  return mirrorArtifacts;
}

function backupSummariesDb(antigravityDir: string, dbPath: string): string | undefined {
  return backupFileWithSidecars(antigravityDir, dbPath, "conversation_summaries", ".db");
}

function upsertConversationSummaryRow(
  dbPath: string,
  row: {
    conversationId: string;
    title: string;
    preview: string;
    stepCount: number;
    lastModifiedTime: string;
    workspaceUris: string;
    status: string;
    projectId: string;
    parentConversationId: string;
    nestingDepth: number;
  },
): void {
  mkdirSync(dirname(dbPath), { recursive: true });
  const db = new Database(dbPath);
  try {
    db.exec("PRAGMA busy_timeout = 3000;");
    db.exec(`
      CREATE TABLE IF NOT EXISTS conversation_summaries (
        conversation_id text PRIMARY KEY,
        title text NOT NULL DEFAULT "",
        preview text NOT NULL DEFAULT "",
        step_count integer NOT NULL DEFAULT 0,
        last_modified_time datetime NOT NULL,
        workspace_uris text NOT NULL,
        status text NOT NULL DEFAULT "",
        source text NOT NULL DEFAULT "",
        project_id text NOT NULL DEFAULT "",
        agent_name text NOT NULL DEFAULT "",
        parent_conversation_id text NOT NULL DEFAULT "",
        nesting_depth integer NOT NULL DEFAULT 0
      );
    `);

    // Inspect actual table columns to stay forward-compatible across Antigravity DB schema versions
    const tableInfo = db
      .query<{ name: string }, []>("PRAGMA table_info(conversation_summaries)")
      .all();
    const existingCols = new Set(tableInfo.map((c) => c.name));

    const formattedTime = formatSqliteTimestamp(row.lastModifiedTime);
    const valuesByCol: Record<string, string | number> = {
      conversation_id: row.conversationId,
      title: row.title,
      preview: row.preview,
      step_count: row.stepCount,
      last_modified_time: formattedTime,
      last_user_input_time: formattedTime,
      workspace_uris: row.workspaceUris,
      status: row.status,
      project_id: row.projectId,
      parent_conversation_id: row.parentConversationId,
      nesting_depth: row.nestingDepth,
    };

    const cols = Object.keys(valuesByCol).filter((col) => existingCols.has(col));
    if (!cols.includes("conversation_id")) {
      throw new Error(
        `Antigravity conversation_summaries.db at "${dbPath}" is missing expected column "conversation_id".`,
      );
    }

    const placeholders = cols.map(() => "?").join(", ");
    const updates = cols
      .filter((col) => col !== "conversation_id")
      .map((col) => `${col} = excluded.${col}`)
      .join(", ");
    const params = cols.map((col) => valuesByCol[col]!);

    const sql =
      updates.length > 0
        ? `INSERT INTO conversation_summaries (${cols.join(", ")}) VALUES (${placeholders}) ON CONFLICT(conversation_id) DO UPDATE SET ${updates}`
        : `INSERT OR IGNORE INTO conversation_summaries (${cols.join(", ")}) VALUES (${placeholders})`;

    db.query(sql).run(...params);
  } finally {
    db.close();
  }
}

/**
 * Experimental: Restores a mirrored Antigravity native `.db` (SQLite) or legacy `.pb`
 * conversation file (supporting cross-surface snapshots from both `antigravity` and
 * `agy-cli`), its `brain/<id>/` artifacts & transcript logs, and upserts
 * `conversation_summaries.db` (with automatic pre-write backups, stale WAL/SHM cleanup,
 * and workspace URI remapping for the target machine).
 */
export function restoreAntigravityNativeMirror(
  antigravityDir: string,
  snapshot: HistoricalSessionSnapshot,
  options: RestoreSessionOptions,
): RestoreSessionResult {
  const handoffBundle = materializeHandoffBundle(options.paths, snapshot, {
    outDir: options.outDir,
    targetHarness: "antigravity",
  });

  const dbArtifact =
    snapshot.artifacts.find((a) => a.relativeName === ANTIGRAVITY_NATIVE_DB_KEY) ??
    snapshot.artifacts.find((a) => a.relativeName === CROSS_SURFACE_AGY_CLI_DB_KEY);
  const pbArtifact =
    snapshot.artifacts.find((a) => a.relativeName === ANTIGRAVITY_NATIVE_PB_KEY) ??
    snapshot.artifacts.find((a) => a.relativeName === CROSS_SURFACE_AGY_CLI_PB_KEY);

  const nativeArtifact = dbArtifact ?? pbArtifact;
  const nativeKind: "db" | "pb" = dbArtifact ? "db" : "pb";

  if (!nativeArtifact) {
    throw new Error(
      `Session "${snapshot.meta.slug}" does not contain a native Antigravity .db or .pb mirror (${ANTIGRAVITY_NATIVE_DB_KEY} / ${ANTIGRAVITY_NATIVE_PB_KEY}). Re-commit it on the source machine with huma >= 0.2.3, or run without --mode native.`,
    );
  }
  if (nativeArtifact.content === null || nativeArtifact.missingBlob) {
    throw new Error(
      `Native Antigravity .${nativeKind} blob for "${snapshot.meta.slug}" is not cached locally yet. Run "huma pull" first.`,
    );
  }
  if (nativeKind === "db" && !isValidSqliteBytes(nativeArtifact.content)) {
    throw new Error(
      `Native Antigravity .db mirror for "${snapshot.meta.slug}" is not a valid SQLite database.`,
    );
  }

  let savedSummary: Partial<AntigravitySummaryRow> | null = null;
  const summaryArtifact =
    snapshot.artifacts.find((a) => a.relativeName === ANTIGRAVITY_NATIVE_SUMMARY_KEY) ??
    snapshot.artifacts.find((a) => a.relativeName === CROSS_SURFACE_AGY_CLI_SUMMARY_KEY);
  if (summaryArtifact?.content) {
    try {
      savedSummary = JSON.parse(
        new TextDecoder("utf-8").decode(summaryArtifact.content),
      ) as Partial<AntigravitySummaryRow>;
    } catch {
      savedSummary = null;
    }
  }

  const rawConvId =
    savedSummary?.conversationId ?? snapshot.meta.sourceConversationId ?? snapshot.meta.id;
  const conversationId = sanitizeAntigravityConversationId(rawConvId);

  const targetConvPath = join(antigravityDir, "conversations", `${conversationId}.${nativeKind}`);
  if (existsSync(targetConvPath) && !options.force) {
    const matchesExisting =
      nativeKind === "db"
        ? sqliteDbContentEquals(targetConvPath, nativeArtifact.content)
        : bytesEqual(new Uint8Array(readFileSync(targetConvPath)), nativeArtifact.content);
    if (!matchesExisting) {
      throw new Error(
        `Antigravity conversation file "${targetConvPath}" already exists with different content. Quit Antigravity and re-run with --force to overwrite it.`,
      );
    }
  }

  if (options.dryRun) {
    return {
      harness: "antigravity",
      mode: "native",
      conversationId,
      nativePath: targetConvPath,
      handoffBundle,
      instructions: `[dry-run] Would restore native Antigravity .${nativeKind} mirror (${nativeArtifact.content.byteLength} B) to ${targetConvPath} and update conversation_summaries.db.`,
    };
  }

  // 1. Back up conversation_summaries.db AND any existing conversations/<id>.db/.pb (+ sidecars)
  const summariesDbPath = join(antigravityDir, "conversation_summaries.db");
  const summariesBackupPath = backupSummariesDb(antigravityDir, summariesDbPath);
  const convBackupPath = backupFileWithSidecars(
    antigravityDir,
    targetConvPath,
    `conversation-${conversationId}`,
    `.${nativeKind}`,
  );
  const backupPath = summariesBackupPath ?? convBackupPath;

  // 2. Atomically write conversations/<id>.db (or .pb) and remove stale -wal/-shm sidecars for .db
  writeFileAtomic(targetConvPath, nativeArtifact.content);
  if (nativeKind === "db") {
    removeSqliteSidecars(targetConvPath);
  }

  // 3. Hydrate brain/<id>/ user artifacts + mirrored raw transcripts
  const brainConvDir = join(antigravityDir, "brain", conversationId);
  mkdirSync(brainConvDir, { recursive: true });

  for (const art of snapshot.artifacts) {
    if (art.content === null || art.missingBlob) continue;
    const safeRel = posix.normalize(art.relativeName.replace(/\\/g, "/").replace(/^\/+/, ""));
    if (!safeRel || safeRel === "." || safeRel === ".." || safeRel.startsWith("../") || safeRel.includes("\0")) {
      continue;
    }

    if (
      safeRel === ANTIGRAVITY_NATIVE_TRANSCRIPT_KEY ||
      safeRel === CROSS_SURFACE_AGY_CLI_TRANSCRIPT_KEY
    ) {
      writeFileAtomic(
        join(brainConvDir, ".system_generated", "logs", "transcript.jsonl"),
        art.content,
      );
      continue;
    }
    if (
      safeRel === ANTIGRAVITY_NATIVE_TRANSCRIPT_FULL_KEY ||
      safeRel === CROSS_SURFACE_AGY_CLI_TRANSCRIPT_FULL_KEY
    ) {
      writeFileAtomic(
        join(brainConvDir, ".system_generated", "logs", "transcript_full.jsonl"),
        art.content,
      );
      continue;
    }
    if (safeRel === ".huma-native" || safeRel.startsWith(".huma-native/")) {
      continue;
    }

    writeFileAtomic(join(brainConvDir, ...safeRel.split("/")), art.content);
  }

  // 4. Remap workspace URI to this machine's local project directory and upsert summary index
  let workspaceUris = "";
  if (options.targetProjectPath) {
    workspaceUris = JSON.stringify([pathToFileURL(resolve(options.targetProjectPath)).toString()]);
  } else if (savedSummary?.workspacePaths && savedSummary.workspacePaths.length > 0) {
    workspaceUris = JSON.stringify(
      savedSummary.workspacePaths.map((p) => pathToFileURL(resolve(p)).toString()),
    );
  }

  const firstUserTurn = snapshot.turns.find((t) => t.role === "user");
  const preview =
    savedSummary?.preview ||
    (firstUserTurn ? firstUserTurn.content.replace(/\s+/g, " ").trim().slice(0, 140) : "");

  upsertConversationSummaryRow(summariesDbPath, {
    conversationId,
    title: savedSummary?.title || snapshot.meta.title,
    preview,
    stepCount: savedSummary?.stepCount ?? snapshot.turns.length,
    lastModifiedTime: savedSummary?.lastModifiedTime ?? snapshot.meta.updatedAt,
    workspaceUris,
    status: savedSummary?.status || "CASCADE_RUN_STATUS_IDLE",
    projectId: options.projectId ?? savedSummary?.projectId ?? "",
    parentConversationId: savedSummary?.parentConversationId ?? "",
    nestingDepth: savedSummary?.nestingDepth ?? 0,
  });

  const fileLabel = nativeKind === "db" ? "DB File:   " : "PB File:   ";
  const instructions = [
    `Restored experimental Antigravity native mirror for "${snapshot.meta.title}" (${conversationId}):`,
    `  ${fileLabel}${targetConvPath}`,
    `  Brain Dir: ${brainConvDir}`,
    ...(summariesBackupPath ? [`  DB Backup: ${summariesBackupPath}`] : []),
    ...(convBackupPath ? [`  Conv Bak:  ${convBackupPath}`] : []),
    `  Important: Fully quit and reopen Antigravity if it is currently running so it reloads the conversation in the sidebar.`,
  ].join("\n");

  return {
    harness: "antigravity",
    mode: "native",
    conversationId,
    nativePath: targetConvPath,
    backupPath,
    handoffBundle,
    instructions,
  };
}
