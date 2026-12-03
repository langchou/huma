import { Database } from "bun:sqlite";
import {
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  realpathSync,
  renameSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { homedir, tmpdir } from "node:os";
import { basename, dirname, join, posix, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import {
  type HistoricalSessionSnapshot,
  isMacOsTccProtectedPath,
  materializeHandoffBundle,
} from "@huma/core";
import type {
  ExportedArtifact,
  RestoreSessionOptions,
  RestoreSessionResult,
} from "../types.ts";
import {
  patchCascadeTrajectorySummary,
  patchTrajectoryMetadataBlob,
  synthesizeCascadeTrajectorySummary,
  upsertSummariesStateProto,
} from "./proto-wire.ts";
import {
  type AntigravitySummaryRow,
  readConversationRawSummaryBlob,
} from "./summary-db.ts";

export const ANTIGRAVITY_NATIVE_PREFIX = ".huma-native/antigravity";
export const ANTIGRAVITY_NATIVE_DB_KEY = `${ANTIGRAVITY_NATIVE_PREFIX}/conversation.db`;
export const ANTIGRAVITY_NATIVE_PB_KEY = `${ANTIGRAVITY_NATIVE_PREFIX}/conversation.pb`;
export const ANTIGRAVITY_NATIVE_SUMMARY_KEY = `${ANTIGRAVITY_NATIVE_PREFIX}/summary.json`;
export const ANTIGRAVITY_NATIVE_RAW_SUMMARY_KEY = `${ANTIGRAVITY_NATIVE_PREFIX}/raw_summary.pb`;
export const ANTIGRAVITY_NATIVE_ANNOTATIONS_KEY = `${ANTIGRAVITY_NATIVE_PREFIX}/annotations.pbtxt`;
export const ANTIGRAVITY_NATIVE_TRANSCRIPT_KEY = `${ANTIGRAVITY_NATIVE_PREFIX}/transcript.jsonl`;
export const ANTIGRAVITY_NATIVE_TRANSCRIPT_FULL_KEY = `${ANTIGRAVITY_NATIVE_PREFIX}/transcript_full.jsonl`;

const CROSS_SURFACE_AGY_CLI_PREFIX = ".huma-native/agy-cli";
const CROSS_SURFACE_AGY_CLI_DB_KEY = `${CROSS_SURFACE_AGY_CLI_PREFIX}/conversation.db`;
const CROSS_SURFACE_AGY_CLI_PB_KEY = `${CROSS_SURFACE_AGY_CLI_PREFIX}/conversation.pb`;
const CROSS_SURFACE_AGY_CLI_SUMMARY_KEY = `${CROSS_SURFACE_AGY_CLI_PREFIX}/summary.json`;
const CROSS_SURFACE_AGY_CLI_RAW_SUMMARY_KEY = `${CROSS_SURFACE_AGY_CLI_PREFIX}/raw_summary.pb`;
const CROSS_SURFACE_AGY_CLI_ANNOTATIONS_KEY = `${CROSS_SURFACE_AGY_CLI_PREFIX}/annotations.pbtxt`;
const CROSS_SURFACE_AGY_CLI_TRANSCRIPT_KEY = `${CROSS_SURFACE_AGY_CLI_PREFIX}/transcript.jsonl`;
const CROSS_SURFACE_AGY_CLI_TRANSCRIPT_FULL_KEY = `${CROSS_SURFACE_AGY_CLI_PREFIX}/transcript_full.jsonl`;

export const DESKTOP_SUMMARIES_PROTO_FILENAME = "agyhub_summaries_proto.pb";
export const CLI_SUMMARIES_PROTO_FILENAME = "jetbox_summaries_proto.pb";

/**
 * Full 21-column Antigravity 2.36 `conversation_summaries` schema (identical for Desktop & CLI).
 * Using all 21 columns prevents `language_server`'s GORM auto-migration from failing with
 * `Cannot add a NOT NULL column with default value NULL` (`corrupt_on_open` wipe) on fresh machines.
 */
export const ANTIGRAVITY_SUMMARIES_TABLE_DDL = `
  CREATE TABLE IF NOT EXISTS \`conversation_summaries\` (
    \`conversation_id\` text,
    \`title\` text NOT NULL DEFAULT "",
    \`preview\` text NOT NULL DEFAULT "",
    \`step_count\` integer NOT NULL DEFAULT 0,
    \`last_modified_time\` datetime NOT NULL,
    \`workspace_uris\` text NOT NULL,
    \`status\` text NOT NULL DEFAULT "",
    \`source\` text NOT NULL DEFAULT "",
    \`project_id\` text NOT NULL DEFAULT "",
    \`agent_name\` text NOT NULL DEFAULT "",
    \`parent_conversation_id\` text NOT NULL DEFAULT "",
    \`nesting_depth\` integer NOT NULL DEFAULT 0,
    \`battle_id\` text NOT NULL DEFAULT "",
    \`winning_conversation_id\` text NOT NULL DEFAULT "",
    \`not_fully_idle\` numeric NOT NULL DEFAULT false,
    \`killed\` numeric NOT NULL DEFAULT false,
    \`last_user_input_time\` datetime NOT NULL,
    \`last_user_input_step_index\` integer NOT NULL DEFAULT -1,
    \`app_data_dir\` text NOT NULL DEFAULT "",
    \`raw_summary\` blob,
    \`group_id\` text NOT NULL DEFAULT "",
    PRIMARY KEY (\`conversation_id\`)
  );
`;

const SAFE_CONVERSATION_ID_REGEX = /^[A-Za-z0-9][A-Za-z0-9._-]*$/;
const SQLITE_HEADER_MAGIC = new TextEncoder().encode("SQLite format 3\0");

function bytesEqual(a: Uint8Array, b: Uint8Array): boolean {
  if (a.byteLength !== b.byteLength) return false;
  for (let i = 0; i < a.byteLength; i += 1) {
    if (a[i] !== b[i]) return false;
  }
  return true;
}

function canonicalizeFsPath(p: string): string {
  const abs = resolve(p);
  if (isMacOsTccProtectedPath(abs)) {
    return abs;
  }
  try {
    return realpathSync(abs);
  } catch {
    return abs;
  }
}

function writeFileAtomic(targetPath: string, bytes: Uint8Array | string): void {
  mkdirSync(dirname(targetPath), { recursive: true });
  const tmpPath = `${targetPath}.huma-tmp-${process.pid}-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
  try {
    if (typeof bytes === "string") {
      writeFileSync(tmpPath, bytes, "utf-8");
    } else {
      writeFileSync(tmpPath, bytes);
    }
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
 * Resolves the target machine's Antigravity `projectId` by scanning
 * `<geminiDir>/config/projects/*.json` (`projectResources.resources[*].gitFolder.folderUri`
 * or `.folderUri`) against `targetProjectPath`.
 *
 * Precedence:
 * 1. Explicit `options.explicitProjectId` (`--project-id`)
 * 2. Matching project UUID registered in `~/.gemini/config/projects/*.json` on this machine
 * 3. `options.fallbackProjectId` (`"outside-of-project"` for Desktop, `"default-cli-project"` for CLI)
 *
 * Never copies an orphaned project UUID from Machine A!
 */
export function resolveAntigravityMachineProjectId(
  antigravityBaseDir: string,
  options: {
    targetProjectPath?: string | null;
    explicitProjectId?: string;
    fallbackProjectId: string;
  },
): string {
  if (options.explicitProjectId && options.explicitProjectId.trim().length > 0) {
    return options.explicitProjectId.trim();
  }

  if (!options.targetProjectPath || !options.targetProjectPath.trim()) {
    return options.fallbackProjectId;
  }

  const projectsConfigDir = join(dirname(resolve(antigravityBaseDir)), "config", "projects");
  if (!existsSync(projectsConfigDir)) {
    return options.fallbackProjectId;
  }

  const targetCanonical = canonicalizeFsPath(options.targetProjectPath);
  let bestPrefixMatch: { id: string; length: number } | null = null;

  let entries: string[];
  try {
    entries = readdirSync(projectsConfigDir)
      .filter((name) => name.endsWith(".json"))
      .sort();
  } catch {
    return options.fallbackProjectId;
  }

  for (const filename of entries) {
    const absPath = join(projectsConfigDir, filename);
    try {
      const parsed = JSON.parse(readFileSync(absPath, "utf-8")) as {
        id?: unknown;
        projectResources?: {
          resources?: Array<{
            folderUri?: unknown;
            gitFolder?: { folderUri?: unknown };
          }>;
        };
      };
      const projectId =
        typeof parsed.id === "string" && parsed.id.trim().length > 0
          ? parsed.id.trim()
          : basename(filename, ".json");
      const resources = parsed.projectResources?.resources;
      if (!Array.isArray(resources)) {
        continue;
      }

      for (const res of resources) {
        const uri =
          typeof res?.gitFolder?.folderUri === "string"
            ? res.gitFolder.folderUri
            : typeof res?.folderUri === "string"
              ? res.folderUri
              : null;
        if (!uri || !uri.trim()) continue;

        let localPath: string;
        if (uri.startsWith("file://")) {
          try {
            localPath = fileURLToPath(uri);
          } catch {
            localPath = decodeURIComponent(uri.slice("file://".length));
          }
        } else {
          localPath = uri;
        }

        const candidateCanonical = canonicalizeFsPath(localPath);
        if (candidateCanonical === targetCanonical) {
          return projectId;
        }
        if (targetCanonical.startsWith(`${candidateCanonical}/`)) {
          if (!bestPrefixMatch || candidateCanonical.length > bestPrefixMatch.length) {
            bestPrefixMatch = { id: projectId, length: candidateCanonical.length };
          }
        }
      }
    } catch {
      // Ignore malformed project JSON files
    }
  }

  return bestPrefixMatch?.id ?? options.fallbackProjectId;
}

export interface PreparedConversationDbResult {
  dbBytes: Uint8Array;
  trajectoryId: string | null;
  stepCountFromDb: number | null;
  patchedTrajectoryMetadata: Uint8Array | null;
}

/**
 * Opens a clean snapshot of `conversations/<id>.db` in an isolated temp directory,
 * extracts `trajectory_meta.trajectory_id` and `steps` count, and wire-safely patches
 * `trajectory_metadata_blob.data` so Machine B's workspace URIs and `projectId` are
 * recognized by Antigravity `language_server` (`ListConversations` & sidebar grouping).
 */
export function preparePatchedConversationDbBytes(
  rawDbBytes: Uint8Array,
  options: {
    conversationId: string;
    workspaceUris: string[];
    projectId: string;
    createdAtIso?: string;
  },
): PreparedConversationDbResult {
  const workDir = mkdtempSync(join(tmpdir(), "huma-agy-patch-"));
  try {
    const stagedPath = join(workDir, "conversation.db");
    writeFileSync(stagedPath, rawDbBytes);

    let trajectoryId: string | null = null;
    let stepCountFromDb: number | null = null;
    let patchedTrajectoryMetadata: Uint8Array | null = null;
    let modified = false;

    const db = new Database(stagedPath);
    try {
      db.exec("PRAGMA busy_timeout = 3000;");

      const tables = new Set(
        db
          .query<{ name: string }, []>("SELECT name FROM sqlite_master WHERE type = 'table'")
          .all()
          .map((t) => t.name),
      );

      if (tables.has("trajectory_meta")) {
        try {
          const metaRow = db
            .query<{ trajectory_id?: string }, []>("SELECT trajectory_id FROM trajectory_meta LIMIT 1")
            .get();
          if (metaRow?.trajectory_id && metaRow.trajectory_id.trim().length > 0) {
            trajectoryId = metaRow.trajectory_id.trim();
          }
        } catch {
          // Ignore non-standard trajectory_meta schema
        }
      }

      if (tables.has("steps")) {
        try {
          const countRow = db.query<{ cnt: number }, []>("SELECT count(*) AS cnt FROM steps").get();
          if (countRow && typeof countRow.cnt === "number") {
            stepCountFromDb = countRow.cnt;
          }
        } catch {
          // Ignore non-standard steps schema
        }
      }

      if (tables.has("trajectory_metadata_blob")) {
        const rows = db
          .query<{ id: string; data: Uint8Array | null }, []>(
            "SELECT id, data FROM trajectory_metadata_blob",
          )
          .all();

        if (rows.length > 0) {
          for (const row of rows) {
            const origBytes = row.data ? new Uint8Array(row.data) : new Uint8Array(0);
            try {
              const patched = patchTrajectoryMetadataBlob(origBytes, {
                workspaceUris: options.workspaceUris,
                projectId: options.projectId,
                cascadeId: options.conversationId,
                createdAtIso: options.createdAtIso,
              });
              if (!bytesEqual(origBytes, patched)) {
                db.query("UPDATE trajectory_metadata_blob SET data = ? WHERE id = ?").run(
                  patched,
                  row.id,
                );
                modified = true;
              }
              if (row.id === "main" || patchedTrajectoryMetadata === null) {
                patchedTrajectoryMetadata = patched;
              }
            } catch {
              if (origBytes.byteLength > 0 && patchedTrajectoryMetadata === null) {
                patchedTrajectoryMetadata = origBytes;
              }
            }
          }
        } else if (options.workspaceUris.length > 0 || options.projectId) {
          const synthesized = patchTrajectoryMetadataBlob(new Uint8Array(0), {
            workspaceUris: options.workspaceUris,
            projectId: options.projectId,
            cascadeId: options.conversationId,
            createdAtIso: options.createdAtIso,
          });
          db.query("INSERT INTO trajectory_metadata_blob (id, data) VALUES ('main', ?)").run(
            synthesized,
          );
          patchedTrajectoryMetadata = synthesized;
          modified = true;
        }
      }

      if (modified) {
        const qc = db.query<{ quick_check: string }, []>("PRAGMA quick_check").get();
        if (qc?.quick_check !== "ok") {
          throw new Error(`Patched conversation SQLite DB failed integrity check: ${qc?.quick_check}`);
        }
      }
    } finally {
      db.close();
    }

    const dbBytes = modified ? new Uint8Array(readFileSync(stagedPath)) : rawDbBytes;
    return {
      dbBytes,
      trajectoryId,
      stepCountFromDb,
      patchedTrajectoryMetadata,
    };
  } finally {
    rmSync(workDir, { recursive: true, force: true });
  }
}

export interface BuildFinalRawSummaryInput {
  capturedRawSummaryBytes?: Uint8Array | null;
  title: string;
  stepCount: number;
  trajectoryId: string;
  cascadeId: string;
  createdAtIso: string;
  lastModifiedIso: string;
  lastUserInputIso?: string;
  lastUserInputStepIndex?: number;
  status?: string;
  workspaceUris: string[];
  projectId: string;
  patchedTrajectoryMetadata?: Uint8Array | null;
}

/**
 * Produces a Machine-B-remapped `CascadeTrajectorySummary` protobuf blob by patching
 * a captured `raw_summary.pb` when available or synthesizing a valid summary protobuf
 * for legacy captures that predate `raw_summary.pb`.
 */
export function buildFinalRawSummaryBytes(input: BuildFinalRawSummaryInput): Uint8Array {
  if (input.capturedRawSummaryBytes && input.capturedRawSummaryBytes.byteLength > 0) {
    try {
      return patchCascadeTrajectorySummary(input.capturedRawSummaryBytes, {
        title: input.title,
        workspaceUris: input.workspaceUris,
        projectId: input.projectId,
        patchedTrajectoryMetadata: input.patchedTrajectoryMetadata,
        statusEnum: 1,
      });
    } catch {
      // Fall back to clean synthesis if captured bytes were corrupted
    }
  }

  return synthesizeCascadeTrajectorySummary({
    title: input.title,
    stepCount: input.stepCount,
    trajectoryId: input.trajectoryId,
    cascadeId: input.cascadeId,
    createdAtIso: input.createdAtIso,
    lastModifiedIso: input.lastModifiedIso,
    lastUserInputIso: input.lastUserInputIso,
    lastUserInputStepIndex: input.lastUserInputStepIndex,
    status: input.status,
    workspaceUris: input.workspaceUris,
    projectId: input.projectId,
    patchedTrajectoryMetadata: input.patchedTrajectoryMetadata,
  });
}

/**
 * Backs up and atomically upserts a restored conversation's `CascadeTrajectorySummary` into
 * Antigravity's sidebar index protobuf (`agyhub_summaries_proto.pb` for Desktop,
 * `jetbox_summaries_proto.pb` for CLI), preserving all other conversations on Machine B.
 */
export function upsertSummariesStateProtoFile(
  baseDir: string,
  options: {
    filename: string;
    conversationId: string;
    rawSummary: Uint8Array;
    modTimeUnixSec?: number;
    includeModTimeMap: boolean;
  },
): { protoPath: string; backupPath?: string } {
  const protoPath = join(baseDir, options.filename);
  const backupStem = options.filename.replace(/\.pb$/i, "");
  const backupPath = backupFileWithSidecars(baseDir, protoPath, backupStem, ".pb");

  let existingBytes: Uint8Array | null = null;
  if (existsSync(protoPath) && statSync(protoPath).isFile()) {
    existingBytes = new Uint8Array(readFileSync(protoPath));
  }

  const nextBytes = upsertSummariesStateProto(existingBytes, {
    conversationId: options.conversationId,
    rawSummary: options.rawSummary,
    modTimeUnixSec: options.modTimeUnixSec,
    includeModTimeMap: options.includeModTimeMap,
  });

  writeFileAtomic(protoPath, nextBytes);
  return { protoPath, backupPath };
}

/**
 * Checks whether an Antigravity Desktop `language_server` process is currently running
 * against `antigravityDir` (which caches `agyhub_summaries_proto.pb` in RAM and can
 * overwrite offline edits if Antigravity Desktop is not quit first).
 *
 * Scoped to the user's real `~/.gemini/antigravity` directory (unless `psOutput` is
 * injected for unit testing) so isolated temp-directory tests never false-trigger.
 */
export function detectRunningAntigravityLanguageServer(
  antigravityDir: string,
  options?: { psOutput?: string; realHomeDir?: string },
): { running: boolean; pids: number[] } {
  const realAgyDir = resolve(
    join(options?.realHomeDir ?? homedir(), ".gemini", "antigravity"),
  );
  const targetDir = resolve(antigravityDir);
  if (options?.psOutput === undefined && targetDir !== realAgyDir) {
    return { running: false, pids: [] };
  }

  let output = options?.psOutput;
  if (output === undefined) {
    if (process.platform === "win32") {
      return { running: false, pids: [] };
    }
    try {
      const res = Bun.spawnSync(["ps", "-ax", "-o", "pid=,command="], {
        stdout: "pipe",
        stderr: "ignore",
      });
      if (res.exitCode !== 0) {
        return { running: false, pids: [] };
      }
      output = res.stdout.toString();
    } catch {
      return { running: false, pids: [] };
    }
  }

  const pids: number[] = [];
  for (const line of output.split(/\r?\n/)) {
    const trimmed = line.trim();
    if (!trimmed) continue;
    const match = /^(\d+)\s+(.+)$/.exec(trimmed);
    if (!match) continue;
    const pid = Number.parseInt(match[1]!, 10);
    const cmd = match[2]!;
    if (!cmd.includes("language_server")) continue;
    if (cmd.includes("--app_data_dir antigravity-cli") || cmd.includes("--app_data_dir=antigravity-cli")) {
      continue;
    }
    if (
      cmd.includes("--app_data_dir antigravity") ||
      cmd.includes("--app_data_dir=antigravity") ||
      cmd.includes("Antigravity.app")
    ) {
      if (Number.isFinite(pid)) {
        pids.push(pid);
      }
    }
  }

  return { running: pids.length > 0, pids };
}

/**
 * Captures the native Antigravity per-conversation SQLite `.db` (compacted cleanly
 * from WAL via isolated temp snapshot) or legacy binary `.pb`, along with summary
 * metadata (`summary.json`), raw `CascadeTrajectorySummary` protobuf (`raw_summary.pb`),
 * `annotations/<id>.pbtxt`, and raw transcript logs into `.huma-native/antigravity/*`.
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

  const rawSummaryBytes = readConversationRawSummaryBlob(antigravityDir, safeId);
  if (rawSummaryBytes && rawSummaryBytes.byteLength > 0) {
    mirrorArtifacts.push({
      relativeName: ANTIGRAVITY_NATIVE_RAW_SUMMARY_KEY,
      content: rawSummaryBytes,
      mimeType: "application/x-protobuf",
    });
  }

  const annotationsPath = join(antigravityDir, "annotations", `${safeId}.pbtxt`);
  if (existsSync(annotationsPath) && statSync(annotationsPath).isFile()) {
    mirrorArtifacts.push({
      relativeName: ANTIGRAVITY_NATIVE_ANNOTATIONS_KEY,
      content: new Uint8Array(readFileSync(annotationsPath)),
      mimeType: "text/plain",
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

export interface UpsertConversationSummaryRowInput {
  conversationId: string;
  title: string;
  preview: string;
  stepCount: number;
  lastModifiedTime: string;
  lastUserInputTime?: string;
  lastUserInputStepIndex?: number;
  workspaceUris: string;
  status: string;
  source?: string;
  projectId: string;
  agentName?: string;
  parentConversationId: string;
  nestingDepth: number;
  appDataDir: string;
  rawSummary: Uint8Array;
  groupId?: string;
}

const ANTIGRAVITY_236_MIGRATION_COLUMNS: ReadonlyArray<{ name: string; ddl: string }> = [
  { name: "battle_id", ddl: '`battle_id` text NOT NULL DEFAULT ""' },
  { name: "winning_conversation_id", ddl: '`winning_conversation_id` text NOT NULL DEFAULT ""' },
  { name: "not_fully_idle", ddl: "`not_fully_idle` numeric NOT NULL DEFAULT false" },
  { name: "killed", ddl: "`killed` numeric NOT NULL DEFAULT false" },
  { name: "last_user_input_time", ddl: '`last_user_input_time` datetime NOT NULL DEFAULT ""' },
  { name: "last_user_input_step_index", ddl: "`last_user_input_step_index` integer NOT NULL DEFAULT -1" },
  { name: "app_data_dir", ddl: '`app_data_dir` text NOT NULL DEFAULT ""' },
  { name: "raw_summary", ddl: "`raw_summary` blob" },
  { name: "group_id", ddl: '`group_id` text NOT NULL DEFAULT ""' },
];

/**
 * Creates `conversation_summaries.db` with the full 21-column Antigravity 2.36 schema
 * when missing, safely upgrades legacy 12-column Huma-created DBs in-place so Antigravity
 * never hits `corrupt_on_open`, and dynamically upserts all columns present in the table
 * (including `app_data_dir`, `raw_summary`, `last_user_input_time`, `last_user_input_step_index`).
 */
export function upsertConversationSummaryRow(
  dbPath: string,
  row: UpsertConversationSummaryRowInput,
): void {
  mkdirSync(dirname(dbPath), { recursive: true });
  const db = new Database(dbPath);
  try {
    db.exec("PRAGMA busy_timeout = 3000;");
    db.exec(ANTIGRAVITY_SUMMARIES_TABLE_DDL);

    // Inspect actual table columns and upgrade legacy 12-col DBs safely with defaults
    const tableInfo = db
      .query<{ name: string }, []>("PRAGMA table_info(conversation_summaries)")
      .all();
    const existingCols = new Set(tableInfo.map((c) => c.name));

    for (const col of ANTIGRAVITY_236_MIGRATION_COLUMNS) {
      if (!existingCols.has(col.name)) {
        db.exec(`ALTER TABLE \`conversation_summaries\` ADD COLUMN ${col.ddl};`);
        existingCols.add(col.name);
      }
    }

    if (existingCols.has("last_user_input_time")) {
      db.exec(
        "CREATE INDEX IF NOT EXISTS `idx_conversation_summaries_last_user_input_time` ON `conversation_summaries`(`last_user_input_time`);",
      );
    }
    if (existingCols.has("last_modified_time")) {
      db.exec(
        "CREATE INDEX IF NOT EXISTS `idx_conversation_summaries_last_modified_time` ON `conversation_summaries`(`last_modified_time`);",
      );
    }

    const formattedModifiedTime = formatSqliteTimestamp(row.lastModifiedTime);
    const formattedUserInputTime = formatSqliteTimestamp(
      row.lastUserInputTime ?? row.lastModifiedTime,
    );
    const valuesByCol: Record<string, string | number | Uint8Array> = {
      conversation_id: row.conversationId,
      title: row.title,
      preview: row.preview,
      step_count: row.stepCount,
      last_modified_time: formattedModifiedTime,
      workspace_uris: row.workspaceUris,
      status: row.status,
      source: row.source ?? "",
      project_id: row.projectId,
      agent_name: row.agentName ?? "",
      parent_conversation_id: row.parentConversationId,
      nesting_depth: row.nestingDepth,
      battle_id: "",
      winning_conversation_id: "",
      not_fully_idle: 0,
      killed: 0,
      last_user_input_time: formattedUserInputTime,
      last_user_input_step_index: row.lastUserInputStepIndex ?? -1,
      app_data_dir: row.appDataDir,
      raw_summary: row.rawSummary,
      group_id: row.groupId ?? "",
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
 * Restores a mirrored Antigravity native `.db` (SQLite) or legacy `.pb` conversation file
 * (supporting cross-surface snapshots from both `antigravity` and `agy-cli`), remaps
 * `trajectory_metadata_blob` workspace URIs & Machine B `projectId`, restores `brain/<id>/`
 * artifacts & `annotations/<id>.pbtxt`, upserts `agyhub_summaries_proto.pb` (Desktop sidebar
 * source of truth), and upserts the 21-column `conversation_summaries.db` with `app_data_dir`
 * and `raw_summary`.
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

  const rawSummaryArtifact =
    snapshot.artifacts.find((a) => a.relativeName === ANTIGRAVITY_NATIVE_RAW_SUMMARY_KEY) ??
    snapshot.artifacts.find((a) => a.relativeName === CROSS_SURFACE_AGY_CLI_RAW_SUMMARY_KEY);
  const annotationsArtifact =
    snapshot.artifacts.find((a) => a.relativeName === ANTIGRAVITY_NATIVE_ANNOTATIONS_KEY) ??
    snapshot.artifacts.find((a) => a.relativeName === CROSS_SURFACE_AGY_CLI_ANNOTATIONS_KEY);

  const rawConvId =
    savedSummary?.conversationId ?? snapshot.meta.sourceConversationId ?? snapshot.meta.id;
  const conversationId = sanitizeAntigravityConversationId(rawConvId);

  // Resolve target workspace URI(s) and Machine B projectId (never copy an orphaned Machine A UUID)
  const targetWorkspaceUriList: string[] = [];
  if (options.targetProjectPath) {
    targetWorkspaceUriList.push(pathToFileURL(resolve(options.targetProjectPath)).toString());
  } else if (savedSummary?.workspacePaths && savedSummary.workspacePaths.length > 0) {
    for (const p of savedSummary.workspacePaths) {
      targetWorkspaceUriList.push(pathToFileURL(resolve(p)).toString());
    }
  }
  const workspaceUrisJson =
    targetWorkspaceUriList.length > 0 ? JSON.stringify(targetWorkspaceUriList) : "";

  const resolvedProjectId = resolveAntigravityMachineProjectId(antigravityDir, {
    targetProjectPath: options.targetProjectPath,
    explicitProjectId: options.projectId,
    fallbackProjectId: "outside-of-project",
  });

  // Patch conversations/<id>.db `trajectory_metadata_blob` for Machine B before collision check & write
  let finalConvBytes = nativeArtifact.content;
  let trajectoryId = conversationId;
  let stepCountFromDb: number | null = null;
  let patchedTrajectoryMetadata: Uint8Array | null = null;

  if (nativeKind === "db") {
    const prepared = preparePatchedConversationDbBytes(nativeArtifact.content, {
      conversationId,
      workspaceUris: targetWorkspaceUriList,
      projectId: resolvedProjectId,
      createdAtIso: snapshot.meta.createdAt,
    });
    finalConvBytes = prepared.dbBytes;
    if (prepared.trajectoryId) {
      trajectoryId = prepared.trajectoryId;
    }
    stepCountFromDb = prepared.stepCountFromDb;
    patchedTrajectoryMetadata = prepared.patchedTrajectoryMetadata;
  }

  const targetConvPath = join(antigravityDir, "conversations", `${conversationId}.${nativeKind}`);
  if (existsSync(targetConvPath) && !options.force) {
    const matchesExisting =
      nativeKind === "db"
        ? sqliteDbContentEquals(targetConvPath, finalConvBytes)
        : bytesEqual(new Uint8Array(readFileSync(targetConvPath)), finalConvBytes);
    if (!matchesExisting) {
      throw new Error(
        `Antigravity conversation file "${targetConvPath}" already exists with different content. Quit Antigravity and re-run with --force to overwrite it.`,
      );
    }
  }

  const lsCheck = detectRunningAntigravityLanguageServer(antigravityDir);
  const warnings: string[] = [];
  if (lsCheck.running) {
    warnings.push(
      `Antigravity Desktop is currently running (language_server PID ${lsCheck.pids.join(", ")}). Because Antigravity caches ${DESKTOP_SUMMARIES_PROTO_FILENAME} in RAM, fully quit Antigravity (Cmd+Q) and re-run with --force if the restored session does not appear after reopening.`,
    );
  }

  if (options.dryRun) {
    return {
      harness: "antigravity",
      mode: "native",
      conversationId,
      nativePath: targetConvPath,
      handoffBundle,
      ...(warnings.length > 0 ? { warnings } : {}),
      instructions: `[dry-run] Would restore native Antigravity .${nativeKind} mirror (${finalConvBytes.byteLength} B) to ${targetConvPath}, update ${DESKTOP_SUMMARIES_PROTO_FILENAME} and conversation_summaries.db (projectId=${resolvedProjectId}).`,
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

  // 2. Atomically write patched conversations/<id>.db (or .pb) and remove stale -wal/-shm sidecars
  writeFileAtomic(targetConvPath, finalConvBytes);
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

  // 4. Restore annotations/<id>.pbtxt (preserves custom title & view timestamp in ListConversations)
  const resolvedTitle = savedSummary?.title || snapshot.meta.title;
  const annotationsTargetPath = join(antigravityDir, "annotations", `${conversationId}.pbtxt`);
  if (annotationsArtifact?.content && annotationsArtifact.content.byteLength > 0) {
    writeFileAtomic(annotationsTargetPath, annotationsArtifact.content);
  } else if (!existsSync(annotationsTargetPath) && resolvedTitle.trim().length > 0) {
    writeFileAtomic(annotationsTargetPath, `title:${JSON.stringify(resolvedTitle.trim())}\n`);
  }

  // 5. Patch captured raw_summary.pb or synthesize CascadeTrajectorySummary protobuf for Machine B
  const firstUserTurn = snapshot.turns.find((t) => t.role === "user");
  const preview =
    savedSummary?.preview ||
    (firstUserTurn ? firstUserTurn.content.replace(/\s+/g, " ").trim().slice(0, 140) : "");
  const resolvedStepCount =
    savedSummary?.stepCount ?? stepCountFromDb ?? snapshot.turns.length;
  const resolvedLastModIso = savedSummary?.lastModifiedTime ?? snapshot.meta.updatedAt;
  const resolvedLastUserInputIso =
    savedSummary?.lastUserInputTime ?? resolvedLastModIso;
  const resolvedLastUserInputStepIdx =
    savedSummary?.lastUserInputStepIndex ?? -1;

  const finalRawSummary = buildFinalRawSummaryBytes({
    capturedRawSummaryBytes: rawSummaryArtifact?.content ?? null,
    title: resolvedTitle,
    stepCount: resolvedStepCount,
    trajectoryId,
    cascadeId: conversationId,
    createdAtIso: snapshot.meta.createdAt,
    lastModifiedIso: resolvedLastModIso,
    lastUserInputIso: resolvedLastUserInputIso,
    lastUserInputStepIndex: resolvedLastUserInputStepIdx,
    status: savedSummary?.status || "CASCADE_RUN_STATUS_IDLE",
    workspaceUris: targetWorkspaceUriList,
    projectId: resolvedProjectId,
    patchedTrajectoryMetadata,
  });

  // 6. Upsert Desktop sidebar index (`agyhub_summaries_proto.pb`) — source of truth for JetboxSubscribeToSummaries
  const convFileModTimeSec = Math.floor(statSync(targetConvPath).mtimeMs / 1000);
  const protoResult = upsertSummariesStateProtoFile(antigravityDir, {
    filename: DESKTOP_SUMMARIES_PROTO_FILENAME,
    conversationId,
    rawSummary: finalRawSummary,
    modTimeUnixSec: convFileModTimeSec,
    includeModTimeMap: true,
  });

  // 7. Upsert 21-column conversation_summaries.db with `app_data_dir = "antigravity"` & `raw_summary`
  upsertConversationSummaryRow(summariesDbPath, {
    conversationId,
    title: resolvedTitle,
    preview,
    stepCount: resolvedStepCount,
    lastModifiedTime: resolvedLastModIso,
    lastUserInputTime: resolvedLastUserInputIso,
    lastUserInputStepIndex: resolvedLastUserInputStepIdx,
    workspaceUris: workspaceUrisJson,
    status: "CASCADE_RUN_STATUS_IDLE",
    source: "",
    projectId: resolvedProjectId,
    agentName: savedSummary?.agentName ?? "",
    parentConversationId: savedSummary?.parentConversationId ?? "",
    nestingDepth: savedSummary?.nestingDepth ?? 0,
    appDataDir: "antigravity",
    rawSummary: finalRawSummary,
    groupId: savedSummary?.groupId ?? "",
  });

  const fileLabel = nativeKind === "db" ? "DB File:   " : "PB File:   ";
  const instructions = [
    `Restored Antigravity native mirror for "${resolvedTitle}" (${conversationId}):`,
    `  ${fileLabel}${targetConvPath}`,
    `  Sidebar:   ${protoResult.protoPath}`,
    `  Brain Dir: ${brainConvDir}`,
    `  ProjectID: ${resolvedProjectId}`,
    ...(summariesBackupPath ? [`  DB Backup: ${summariesBackupPath}`] : []),
    ...(protoResult.backupPath ? [`  PB Backup: ${protoResult.backupPath}`] : []),
    ...(convBackupPath ? [`  Conv Bak:  ${convBackupPath}`] : []),
    ...warnings.map((w) => `  WARNING:   ${w}`),
    `  Important: Fully quit and reopen Antigravity if it is currently running so it reloads the conversation in the sidebar.`,
  ].join("\n");

  return {
    harness: "antigravity",
    mode: "native",
    conversationId,
    nativePath: targetConvPath,
    backupPath: backupPath ?? protoResult.backupPath,
    handoffBundle,
    ...(warnings.length > 0 ? { warnings } : {}),
    instructions,
  };
}
