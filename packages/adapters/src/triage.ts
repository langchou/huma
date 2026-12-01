import { extname } from "node:path";
import type { ExportedArtifact } from "./types.ts";

/** Default maximum size for a single non-essential artifact (10 MiB). */
export const DEFAULT_MAX_ARTIFACT_BYTES = 10 * 1024 * 1024;

/**
 * Default threshold for `.huma-native/<harness>/transcript_full.jsonl` (512 KiB).
 * Small full transcripts stay included for lossless `truncated_fields` round-tripping,
 * while multi-MB tool-output logs are skipped by default unless opted in.
 */
export const DEFAULT_MAX_FULL_TRANSCRIPT_BYTES = 512 * 1024;

export type ArtifactTriageCategory =
  | "essential"
  | "user"
  | "redundant"
  | "junk"
  | "media-or-archive"
  | "oversized";

export interface TriagePolicy {
  /**
   * Include `.huma-native/<harness>/transcript_full.jsonl` even when larger than
   * `maxFullTranscriptBytes`. Also enabled via `HUMA_SYNC_FULL_TRANSCRIPT=1`.
   */
  includeFullTranscript?: boolean;
  /**
   * Byte threshold above which `.huma-native/<harness>/transcript_full.jsonl` is skipped
   * unless `includeFullTranscript` is enabled (default 512 KiB).
   */
  maxFullTranscriptBytes?: number;
  /**
   * Include non-essential artifacts larger than `maxArtifactBytes` (default `false`).
   */
  includeLargeArtifacts?: boolean;
  /**
   * Maximum size in bytes for a single non-essential artifact.
   * Defaults to `HUMA_MAX_ARTIFACT_BYTES` or 10 MiB (`DEFAULT_MAX_ARTIFACT_BYTES`).
   */
  maxArtifactBytes?: number;
  /** Optional environment map override (defaults to `process.env`). */
  env?: Record<string, string | undefined>;
}

export interface ResolvedTriagePolicy {
  includeFullTranscript: boolean;
  maxFullTranscriptBytes: number;
  includeLargeArtifacts: boolean;
  maxArtifactBytes: number;
}

export const DEFAULT_TRIAGE_POLICY: Readonly<ResolvedTriagePolicy> = Object.freeze({
  includeFullTranscript: false,
  maxFullTranscriptBytes: DEFAULT_MAX_FULL_TRANSCRIPT_BYTES,
  includeLargeArtifacts: false,
  maxArtifactBytes: DEFAULT_MAX_ARTIFACT_BYTES,
});

export interface ArtifactClassification {
  relativePath: string;
  category: ArtifactTriageCategory;
  include: boolean;
  reason: string;
}

/** Essential native harness mirror files kept regardless of size. */
export const ESSENTIAL_NATIVE_FILENAMES: ReadonlySet<string> = new Set([
  "conversation.db",
  "conversation.pb",
  "summary.json",
  "raw_summary.pb",
  "annotations.pbtxt",
  "transcript.jsonl",
]);

/** Ephemeral, cache, build, and capture directories skipped by default. */
export const JUNK_DIRECTORY_NAMES: ReadonlySet<string> = new Set([
  "__pycache__",
  "node_modules",
  "dist",
  "build",
  ".cache",
  "tmp",
  "temp",
  "downloads",
  "uploads",
  "recordings",
  "videos",
  "browser_sandbox",
  "browser_evidence",
  "scratch",
]);

/** OS/editor junk filenames skipped by default. */
export const JUNK_FILENAMES: ReadonlySet<string> = new Set([
  ".ds_store",
  "thumbs.db",
]);

/** Temporary, log, and bytecode file extensions skipped by default. */
export const JUNK_EXTENSIONS: ReadonlySet<string> = new Set([
  ".tmp",
  ".temp",
  ".bak",
  ".swp",
  ".log",
  ".pyc",
]);

/** Non-essential large media, archive, disk image, and compiled binary extensions skipped by default. */
export const MEDIA_AND_ARCHIVE_EXTENSIONS: ReadonlySet<string> = new Set([
  ".mp4",
  ".mov",
  ".webm",
  ".mkv",
  ".avi",
  ".zip",
  ".tar",
  ".tgz",
  ".gz",
  ".7z",
  ".rar",
  ".dmg",
  ".iso",
  ".exe",
  ".dll",
  ".dylib",
  ".so",
]);

function parseTruthyEnv(raw: string | undefined): boolean {
  if (!raw) return false;
  const normalized = raw.trim().toLowerCase();
  return normalized === "1" || normalized === "true" || normalized === "yes" || normalized === "on";
}

function parsePositiveIntEnv(raw: string | undefined): number | undefined {
  if (!raw) return undefined;
  const parsed = Number(raw.trim());
  if (Number.isFinite(parsed) && parsed > 0) {
    return Math.floor(parsed);
  }
  return undefined;
}

export function resolveTriagePolicy(policy?: TriagePolicy): ResolvedTriagePolicy {
  const env = policy?.env ?? process.env;

  const includeFullTranscript =
    policy?.includeFullTranscript ??
    (parseTruthyEnv(env.HUMA_SYNC_FULL_TRANSCRIPT) || DEFAULT_TRIAGE_POLICY.includeFullTranscript);

  const maxFullTranscriptBytes =
    typeof policy?.maxFullTranscriptBytes === "number" &&
    Number.isFinite(policy.maxFullTranscriptBytes) &&
    policy.maxFullTranscriptBytes >= 0
      ? Math.floor(policy.maxFullTranscriptBytes)
      : DEFAULT_TRIAGE_POLICY.maxFullTranscriptBytes;

  const includeLargeArtifacts =
    policy?.includeLargeArtifacts ?? DEFAULT_TRIAGE_POLICY.includeLargeArtifacts;

  const maxArtifactBytes =
    typeof policy?.maxArtifactBytes === "number" &&
    Number.isFinite(policy.maxArtifactBytes) &&
    policy.maxArtifactBytes > 0
      ? Math.floor(policy.maxArtifactBytes)
      : (parsePositiveIntEnv(env.HUMA_MAX_ARTIFACT_BYTES) ??
        DEFAULT_TRIAGE_POLICY.maxArtifactBytes);

  return {
    includeFullTranscript,
    maxFullTranscriptBytes,
    includeLargeArtifacts,
    maxArtifactBytes,
  };
}

function normalizeRelativePath(rawPath: string): string {
  return rawPath
    .replace(/\\/g, "/")
    .replace(/^(\.\/)+/, "")
    .replace(/^\/+/, "")
    .replace(/\/{2,}/g, "/");
}

/**
 * Returns `true` if `dirName` is a known junk, cache, build, or ephemeral capture directory
 * that should never be traversed when collecting user artifacts.
 */
export function isJunkDirectoryName(dirName: string): boolean {
  const lower = dirName.trim().toLowerCase();
  if (!lower) return false;
  if (JUNK_DIRECTORY_NAMES.has(lower)) {
    return true;
  }
  if (/^task-\d+$/.test(lower)) {
    return true;
  }
  return false;
}

/**
 * Classifies a session artifact path (+ optional byte size) into sync priority categories:
 * - `essential`: Native mirror `.db` / `.pb` / `summary.json` / compact `transcript.jsonl` (always synced, no size cap).
 * - `redundant`: `.huma-native/<harness>/transcript_full.jsonl` (kept when <= 512 KiB for lossless `truncated_fields`, skipped above 512 KiB unless `includeFullTranscript` / `HUMA_SYNC_FULL_TRANSCRIPT=1`).
 * - `junk`: OS metadata, temp/swap/log/bytecode files, and cache/build/scratch/recording dirs.
 * - `media-or-archive`: Non-essential video, archive, disk image, and compiled binary files.
 * - `oversized`: Non-essential artifact exceeding `maxArtifactBytes` (default 10 MiB / `HUMA_MAX_ARTIFACT_BYTES`, opt-out via `includeLargeArtifacts: true`).
 * - `user`: Normal user-created session artifacts (Markdown plans, code snippets, diagrams, screenshots <= 10 MiB, etc.).
 */
export function classifyArtifact(
  relativePath: string,
  sizeBytes?: number,
  policy?: TriagePolicy,
): ArtifactClassification {
  const resolved = resolveTriagePolicy(policy);
  const normalized = normalizeRelativePath(relativePath);
  const segments = normalized.split("/").filter(Boolean);
  const filename = segments[segments.length - 1] ?? "";
  const lowerFilename = filename.toLowerCase();
  const ext = extname(lowerFilename);

  // 1. Native harness mirror paths: `.huma-native/<harness>/<file>`
  if (segments.length === 3 && segments[0] === ".huma-native") {
    if (ESSENTIAL_NATIVE_FILENAMES.has(lowerFilename)) {
      return {
        relativePath: normalized,
        category: "essential",
        include: true,
        reason: `essential native session mirror (${filename})`,
      };
    }

    if (lowerFilename === "transcript_full.jsonl") {
      if (resolved.includeFullTranscript) {
        return {
          relativePath: normalized,
          category: "redundant",
          include: true,
          reason: "full transcript explicitly enabled via includeFullTranscript / HUMA_SYNC_FULL_TRANSCRIPT",
        };
      }
      if (typeof sizeBytes === "number" && sizeBytes <= resolved.maxFullTranscriptBytes) {
        return {
          relativePath: normalized,
          category: "redundant",
          include: true,
          reason: `compact transcript_full.jsonl (${sizeBytes} B <= ${resolved.maxFullTranscriptBytes} B threshold)`,
        };
      }
      return {
        relativePath: normalized,
        category: "redundant",
        include: false,
        reason:
          typeof sizeBytes === "number"
            ? `bloated transcript_full.jsonl (${sizeBytes} B > ${resolved.maxFullTranscriptBytes} B); set HUMA_SYNC_FULL_TRANSCRIPT=1 to include`
            : "redundant transcript_full.jsonl skipped by default; set HUMA_SYNC_FULL_TRANSCRIPT=1 to include",
      };
    }
  }

  // 2. Junk / cache / build / capture directories
  for (let i = 0; i < segments.length - 1; i += 1) {
    const dirSeg = segments[i]!;
    if (isJunkDirectoryName(dirSeg)) {
      return {
        relativePath: normalized,
        category: "junk",
        include: false,
        reason: `inside excluded junk/cache/build directory "${dirSeg}/"`,
      };
    }
  }

  // 3. Junk OS / temp / swap / log / bytecode filenames & extensions
  if (JUNK_FILENAMES.has(lowerFilename)) {
    return {
      relativePath: normalized,
      category: "junk",
      include: false,
      reason: `OS metadata junk file "${filename}"`,
    };
  }
  if (ext && JUNK_EXTENSIONS.has(ext)) {
    return {
      relativePath: normalized,
      category: "junk",
      include: false,
      reason: `temporary/cache/log file extension "${ext}"`,
    };
  }

  // 4. Non-essential large media, archives, disk images, and native binaries
  if (ext && MEDIA_AND_ARCHIVE_EXTENSIONS.has(ext)) {
    return {
      relativePath: normalized,
      category: "media-or-archive",
      include: false,
      reason: `non-essential media, archive, or binary extension "${ext}"`,
    };
  }

  // 5. Single non-essential artifact size cap (default 10 MiB)
  if (
    typeof sizeBytes === "number" &&
    sizeBytes > resolved.maxArtifactBytes &&
    !resolved.includeLargeArtifacts
  ) {
    return {
      relativePath: normalized,
      category: "oversized",
      include: false,
      reason: `non-essential artifact (${sizeBytes} B) exceeds max size cap (${resolved.maxArtifactBytes} B)`,
    };
  }

  return {
    relativePath: normalized,
    category: "user",
    include: true,
    reason: "user session artifact",
  };
}

/**
 * Returns `true` if the artifact should be synced under `policy` (defaulting to `DEFAULT_TRIAGE_POLICY` + env).
 */
export function shouldIncludeArtifact(
  relativePath: string,
  sizeBytes?: number,
  policy?: TriagePolicy,
): boolean {
  return classifyArtifact(relativePath, sizeBytes, policy).include;
}

export interface TriagedArtifactFilterResult {
  included: ExportedArtifact[];
  skipped: Array<{ artifact: ExportedArtifact; classification: ArtifactClassification }>;
}

/**
 * Filters exported session artifacts according to `TriagePolicy`, separating included items from skipped ones.
 */
export function filterTriagedArtifacts(
  artifacts: readonly ExportedArtifact[],
  policy?: TriagePolicy,
): TriagedArtifactFilterResult {
  const included: ExportedArtifact[] = [];
  const skipped: Array<{ artifact: ExportedArtifact; classification: ArtifactClassification }> = [];

  for (const artifact of artifacts) {
    const classification = classifyArtifact(
      artifact.relativeName,
      artifact.content.byteLength,
      policy,
    );
    if (classification.include) {
      included.push(artifact);
    } else {
      skipped.push({ artifact, classification });
    }
  }

  return { included, skipped };
}
