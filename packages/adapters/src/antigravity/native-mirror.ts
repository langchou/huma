import { Database } from "bun:sqlite";
import {
  copyFileSync,
  existsSync,
  mkdirSync,
  readFileSync,
  renameSync,
  writeFileSync,
} from "node:fs";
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
export const ANTIGRAVITY_NATIVE_PB_KEY = `${ANTIGRAVITY_NATIVE_PREFIX}/conversation.pb`;
export const ANTIGRAVITY_NATIVE_SUMMARY_KEY = `${ANTIGRAVITY_NATIVE_PREFIX}/summary.json`;
export const ANTIGRAVITY_NATIVE_TRANSCRIPT_KEY = `${ANTIGRAVITY_NATIVE_PREFIX}/transcript.jsonl`;
export const ANTIGRAVITY_NATIVE_TRANSCRIPT_FULL_KEY = `${ANTIGRAVITY_NATIVE_PREFIX}/transcript_full.jsonl`;

function bytesEqual(a: Uint8Array, b: Uint8Array): boolean {
  if (a.byteLength !== b.byteLength) return false;
  for (let i = 0; i < a.byteLength; i += 1) {
    if (a[i] !== b[i]) return false;
  }
  return true;
}

function writeFileAtomic(targetPath: string, bytes: Uint8Array): void {
  mkdirSync(dirname(targetPath), { recursive: true });
  const tmpPath = `${targetPath}.huma-tmp-${process.pid}-${Date.now()}`;
  writeFileSync(tmpPath, bytes);
  renameSync(tmpPath, targetPath);
}

function formatSqliteTimestamp(iso: string): string {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) {
    return new Date().toISOString().replace("T", " ").replace("Z", "+00:00");
  }
  return d.toISOString().replace("T", " ").replace("Z", "+00:00");
}

function sanitizeConversationId(rawId: string): string {
  const trimmed = rawId.trim();
  if (!trimmed || trimmed.includes("/") || trimmed.includes("\\") || trimmed.includes("..")) {
    throw new Error(`Invalid Antigravity conversation ID: "${rawId}"`);
  }
  return trimmed;
}

/**
 * Captures the native Antigravity binary conversation `.pb`, summary metadata,
 * and raw transcript logs into `.huma-native/antigravity/*` artifacts whenever
 * `conversations/<conversationId>.pb` exists on disk.
 *
 * Large `.pb` files (>1 MiB) are automatically offloaded into Huma's content-addressed
 * Blob Store (`.huma-blob.json`) by `HumaRepository.writeArtifact`.
 */
export function collectAntigravityNativeMirror(
  antigravityDir: string,
  conversationId: string,
  dbRow?: AntigravitySummaryRow,
): ExportedArtifact[] {
  const pbPath = join(antigravityDir, "conversations", `${conversationId}.pb`);
  if (!existsSync(pbPath)) {
    return [];
  }

  const mirrorArtifacts: ExportedArtifact[] = [
    {
      relativeName: ANTIGRAVITY_NATIVE_PB_KEY,
      content: new Uint8Array(readFileSync(pbPath)),
      mimeType: "application/octet-stream",
    },
  ];

  if (dbRow) {
    mirrorArtifacts.push({
      relativeName: ANTIGRAVITY_NATIVE_SUMMARY_KEY,
      content: new TextEncoder().encode(`${JSON.stringify(dbRow, null, 2)}\n`),
      mimeType: "application/json",
    });
  }

  const logsDir = join(antigravityDir, "brain", conversationId, ".system_generated", "logs");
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
  if (!existsSync(dbPath)) {
    return undefined;
  }
  const backupsDir = join(antigravityDir, ".huma-backups");
  mkdirSync(backupsDir, { recursive: true });
  const stamp = new Date().toISOString().replace(/[:.]/g, "-");
  const backupPath = join(backupsDir, `conversation_summaries.${stamp}.db`);
  copyFileSync(dbPath, backupPath);
  for (const suffix of ["-wal", "-shm"]) {
    const sidecar = `${dbPath}${suffix}`;
    if (existsSync(sidecar)) {
      copyFileSync(sidecar, `${backupPath}${suffix}`);
    }
  }
  return backupPath;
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

    const valuesByCol: Record<string, string | number> = {
      conversation_id: row.conversationId,
      title: row.title,
      preview: row.preview,
      step_count: row.stepCount,
      last_modified_time: formatSqliteTimestamp(row.lastModifiedTime),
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
 * Experimental: Restores a mirrored Antigravity native `.pb` conversation file,
 * its `brain/<id>/` artifacts & transcript logs, and upserts `conversation_summaries.db`
 * (with automatic pre-write backup and workspace URI remapping for the target machine).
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

  const pbArtifact = snapshot.artifacts.find(
    (a) => a.relativeName === ANTIGRAVITY_NATIVE_PB_KEY,
  );
  if (!pbArtifact) {
    throw new Error(
      `Session "${snapshot.meta.slug}" does not contain a native Antigravity .pb mirror (${ANTIGRAVITY_NATIVE_PB_KEY}). Re-commit it on the source machine with huma >= 0.2.0, or run without --mode native.`,
    );
  }
  if (pbArtifact.content === null || pbArtifact.missingBlob) {
    throw new Error(
      `Native Antigravity .pb blob for "${snapshot.meta.slug}" is not cached locally yet. Run "huma pull" first.`,
    );
  }

  let savedSummary: Partial<AntigravitySummaryRow> | null = null;
  const summaryArtifact = snapshot.artifacts.find(
    (a) => a.relativeName === ANTIGRAVITY_NATIVE_SUMMARY_KEY,
  );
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
  const conversationId = sanitizeConversationId(rawConvId);

  const pbPath = join(antigravityDir, "conversations", `${conversationId}.pb`);
  if (existsSync(pbPath) && !options.force) {
    const existingBytes = new Uint8Array(readFileSync(pbPath));
    if (!bytesEqual(existingBytes, pbArtifact.content)) {
      throw new Error(
        `Antigravity conversation file "${pbPath}" already exists with different content. Quit Antigravity and re-run with --force to overwrite it.`,
      );
    }
  }

  if (options.dryRun) {
    return {
      harness: "antigravity",
      mode: "native",
      conversationId,
      nativePath: pbPath,
      handoffBundle,
      instructions: `[dry-run] Would restore native Antigravity mirror (${pbArtifact.content.byteLength} B) to ${pbPath} and update conversation_summaries.db.`,
    };
  }

  // 1. Backup conversation_summaries.db before modifying anything
  const dbPath = join(antigravityDir, "conversation_summaries.db");
  const backupPath = backupSummariesDb(antigravityDir, dbPath);

  // 2. Atomically write conversations/<id>.pb
  writeFileAtomic(pbPath, pbArtifact.content);

  // 3. Hydrate brain/<id>/ user artifacts + mirrored raw transcripts
  const brainConvDir = join(antigravityDir, "brain", conversationId);
  mkdirSync(brainConvDir, { recursive: true });

  for (const art of snapshot.artifacts) {
    if (art.content === null || art.missingBlob) continue;
    const safeRel = posix.normalize(art.relativeName.replace(/\\/g, "/")).replace(/^\/+/, "");
    if (!safeRel || safeRel === ".." || safeRel.startsWith("../")) continue;

    if (safeRel === ANTIGRAVITY_NATIVE_TRANSCRIPT_KEY) {
      writeFileAtomic(
        join(brainConvDir, ".system_generated", "logs", "transcript.jsonl"),
        art.content,
      );
      continue;
    }
    if (safeRel === ANTIGRAVITY_NATIVE_TRANSCRIPT_FULL_KEY) {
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

  upsertConversationSummaryRow(dbPath, {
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

  const instructions = [
    `Restored experimental Antigravity native mirror for "${snapshot.meta.title}" (${conversationId}):`,
    `  PB File:   ${pbPath}`,
    `  Brain Dir: ${brainConvDir}`,
    ...(backupPath ? [`  DB Backup: ${backupPath}`] : []),
    `  Important: Fully quit and reopen Antigravity if it is currently running so it reloads the conversation in the sidebar.`,
  ].join("\n");

  return {
    harness: "antigravity",
    mode: "native",
    conversationId,
    nativePath: pbPath,
    backupPath,
    handoffBundle,
    instructions,
  };
}
