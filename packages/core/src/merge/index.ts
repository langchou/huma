import { existsSync, mkdirSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join, posix } from "node:path";
import {
  type HarnessType,
  type MergeConflictResolution,
  MergeRecordSchema,
  parseYamlWithSchema,
  type ProjectMeta,
  ProjectMetaSchema,
  type RepoConfig,
  RepoConfigSchema,
  type SessionMeta,
  SessionMetaSchema,
  stringifyYaml,
} from "../schema/index.ts";
import type { HumaRepository } from "../store/repository.ts";
import { shortHash } from "../utils/hash.ts";
import {
  getSessionArtifactsRelDir,
  getSessionMergesRelDir,
  getSessionMetaRelPath,
  HUMA_SCHEMA_VERSION,
  toRepoAbsPath,
} from "../utils/paths.ts";

export interface ReconcileBranchesOptions {
  /** Expected local branch name (defaults to currently checked-out branch). */
  oursBranch?: string;
  /** Optional human-readable label for `theirsBranch` in MergeRecord / commit messages. */
  theirsLabel?: string;
  /** Optional custom merge commit message. */
  commitMessage?: string;
  /** Inspect merge and conflict resolutions without modifying repository state. */
  dryRun?: boolean;
}

export type ReconcileStatus =
  | "merged"
  | "fast_forwarded"
  | "up_to_date"
  | "skipped_dirty"
  | "dry_run";

export type ReconcileResolutionKind =
  | "repo_config"
  | "project_meta"
  | "session_meta"
  | "session_context"
  | "session_artifact"
  | "session_turn"
  | "other";

export interface ReconcileFileResolution {
  path: string;
  kind: ReconcileResolutionKind;
  chosenSide: "ours" | "theirs" | "synthesized";
  detail: string;
  sessionKey?: string;
  removedOppositePath?: string;
}

export interface ReconcileBranchesResult {
  status: ReconcileStatus;
  merged: boolean;
  skippedDirty: boolean;
  dryRun: boolean;
  oursBranch: string;
  oursCommit: string;
  theirsRef: string;
  theirsCommit: string;
  baseCommit: string | null;
  mergeCommit: string | null;
  shortSha: string | null;
  conflictsDetected: number;
  conflictsResolved: number;
  resolutions: ReconcileFileResolution[];
  sessionsTouched: string[];
  mergeRecordsWritten: string[];
  message: string;
}

type Side = "ours" | "theirs";

const BLOB_POINTER_SUFFIX = ".huma-blob.json";
const ZERO_SHA = "0000000000000000000000000000000000000000";

function parseTimestampMs(iso: string | null | undefined): number {
  if (!iso) {
    return 0;
  }
  const ms = Date.parse(iso);
  return Number.isFinite(ms) ? ms : 0;
}

function earlierIso(a: string, b: string): string {
  const msA = parseTimestampMs(a);
  const msB = parseTimestampMs(b);
  if (msA !== msB) {
    return msA <= msB ? a : b;
  }
  return a <= b ? a : b;
}

function laterIso(a: string, b: string): string {
  const msA = parseTimestampMs(a);
  const msB = parseTimestampMs(b);
  if (msA !== msB) {
    return msA >= msB ? a : b;
  }
  return a >= b ? a : b;
}

/**
 * Returns true strictly when `theirsIso` is newer than `oursIso` (ties go to `ours`).
 */
function isTheirsNewerIso(oursIso: string, theirsIso: string): boolean {
  return parseTimestampMs(theirsIso) > parseTimestampMs(oursIso);
}

interface ParsedSessionPath {
  projectFingerprint: string;
  sessionSlug: string;
  sessionKey: string;
  section: string;
  subPath: string;
}

function parseSessionRepoPath(repoRelPath: string): ParsedSessionPath | null {
  const parts = repoRelPath.split("/");
  if (parts.length < 5 || parts[0] !== "projects" || parts[2] !== "sessions") {
    return null;
  }
  const projectFingerprint = parts[1];
  const sessionSlug = parts[3];
  const section = parts[4];
  if (!projectFingerprint || !sessionSlug || !section) {
    return null;
  }
  return {
    projectFingerprint,
    sessionSlug,
    sessionKey: `${projectFingerprint}/${sessionSlug}`,
    section,
    subPath: parts.slice(5).join("/"),
  };
}

function parseProjectMetaPath(repoRelPath: string): string | null {
  const parts = repoRelPath.split("/");
  if (parts.length === 3 && parts[0] === "projects" && parts[1] && parts[2] === "project.yaml") {
    return parts[1];
  }
  return null;
}

function safeParseProjectMeta(raw: string | null): ProjectMeta | null {
  if (!raw) {
    return null;
  }
  try {
    return parseYamlWithSchema(raw, ProjectMetaSchema);
  } catch {
    return null;
  }
}

function safeParseSessionMeta(raw: string | null): SessionMeta | null {
  if (!raw) {
    return null;
  }
  try {
    return parseYamlWithSchema(raw, SessionMetaSchema);
  } catch {
    return null;
  }
}

function safeParseJsonObject(raw: string | null): Record<string, unknown> | null {
  if (!raw) {
    return null;
  }
  try {
    const parsed = JSON.parse(raw);
    if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
      return parsed as Record<string, unknown>;
    }
    return null;
  } catch {
    return null;
  }
}

function listFilesRecursivePosix(rootDir: string, prefix = ""): string[] {
  if (!existsSync(rootDir)) {
    return [];
  }
  const results: string[] = [];
  for (const entry of readdirSync(rootDir, { withFileTypes: true })) {
    const rel = prefix ? posix.join(prefix, entry.name) : entry.name;
    const abs = join(rootDir, entry.name);
    if (entry.isDirectory()) {
      results.push(...listFilesRecursivePosix(abs, rel));
    } else if (entry.isFile()) {
      results.push(rel);
    }
  }
  return results.sort();
}

function formatMergeFilenameTimestamp(iso: string): string {
  return iso
    .replace(/[-:]/g, "")
    .replace(/\.\d+Z$/, "Z");
}

function decodeUtf8(bytes: Uint8Array | null): string | null {
  if (!bytes) {
    return null;
  }
  return new TextDecoder("utf-8").decode(bytes);
}

/**
 * Lossless structural 3-way merge engine for `~/.huma/repo/`.
 *
 * Uses `git merge --no-commit --no-ff <theirsRef>` inside the clean repository,
 * deterministically resolves all known Canonical IR conflicts (without ever leaving
 * Git conflict markers), enforces the RC-4 inline-vs-blob-pointer exclusivity invariant,
 * records validated `MergeRecord` JSON files for touched sessions, and commits a clean
 * 2-parent Git merge commit. On any error, aborts the merge cleanly so the repository is
 * never left in a half-merged state.
 */
export async function reconcileBranches(
  repo: HumaRepository,
  theirsRef: string,
  options?: ReconcileBranchesOptions,
): Promise<ReconcileBranchesResult> {
  repo.ensureInitialized();
  const dryRun = Boolean(options?.dryRun);
  const theirsLabel = options?.theirsLabel?.trim() || theirsRef;

  const theirsCommit = await repo.resolveRef(theirsRef);
  const gitStatus = await repo.git.status();
  const oursCommit = gitStatus.headCommit;
  if (!oursCommit) {
    throw new Error("Cannot merge into an unborn HEAD (no commits yet).");
  }

  const currentBranch = gitStatus.branch;
  const oursBranch = options?.oursBranch ?? currentBranch ?? "HEAD";
  if (options?.oursBranch && currentBranch !== options.oursBranch) {
    throw new Error(
      `Repository is currently on "${currentBranch ?? "detached HEAD"}", expected branch "${options.oursBranch}".`,
    );
  }

  const baseCommit = await repo.git.mergeBase(oursCommit, theirsCommit);

  // Never attempt a working-tree merge while dirty or while another merge is already in progress.
  if (!gitStatus.isClean || (await repo.git.isMergeInProgress())) {
    return {
      status: "skipped_dirty",
      merged: false,
      skippedDirty: true,
      dryRun,
      oursBranch,
      oursCommit,
      theirsRef,
      theirsCommit,
      baseCommit,
      mergeCommit: null,
      shortSha: null,
      conflictsDetected: 0,
      conflictsResolved: 0,
      resolutions: [],
      sessionsTouched: [],
      mergeRecordsWritten: [],
      message:
        "Skipped merge: repository working tree has uncommitted changes. Commit or clean changes first.",
    };
  }

  // Already up to date (theirs is identical to or already an ancestor of ours)
  if (oursCommit === theirsCommit || (await repo.git.isAncestor(theirsCommit, oursCommit))) {
    return {
      status: "up_to_date",
      merged: false,
      skippedDirty: false,
      dryRun,
      oursBranch,
      oursCommit,
      theirsRef,
      theirsCommit,
      baseCommit,
      mergeCommit: oursCommit,
      shortSha: oursCommit.slice(0, 7),
      conflictsDetected: 0,
      conflictsResolved: 0,
      resolutions: [],
      sessionsTouched: [],
      mergeRecordsWritten: [],
      message: `Already up to date with ${theirsLabel} (${theirsCommit.slice(0, 7)}).`,
    };
  }

  // Strictly behind -> clean fast-forward
  if (await repo.git.isAncestor(oursCommit, theirsCommit)) {
    const diffFiles = await repo.git.diffNameStatus(oursCommit, theirsCommit);
    const sessionsTouchedSet = new Set<string>();
    for (const file of diffFiles) {
      const parsed = parseSessionRepoPath(file.path);
      if (parsed) {
        sessionsTouchedSet.add(parsed.sessionKey);
      }
    }
    const sessionsTouched = Array.from(sessionsTouchedSet).sort();

    if (dryRun) {
      return {
        status: "dry_run",
        merged: false,
        skippedDirty: false,
        dryRun: true,
        oursBranch,
        oursCommit,
        theirsRef,
        theirsCommit,
        baseCommit,
        mergeCommit: null,
        shortSha: null,
        conflictsDetected: 0,
        conflictsResolved: 0,
        resolutions: [],
        sessionsTouched,
        mergeRecordsWritten: [],
        message: `Dry run: "${oursBranch}" can fast-forward cleanly to ${theirsLabel} (${theirsCommit.slice(0, 7)}).`,
      };
    }

    await repo.git.fastForwardTo(theirsCommit);
    return {
      status: "fast_forwarded",
      merged: true,
      skippedDirty: false,
      dryRun: false,
      oursBranch,
      oursCommit,
      theirsRef,
      theirsCommit,
      baseCommit,
      mergeCommit: theirsCommit,
      shortSha: theirsCommit.slice(0, 7),
      conflictsDetected: 0,
      conflictsResolved: 0,
      resolutions: [],
      sessionsTouched,
      mergeRecordsWritten: [],
      message: `Fast-forwarded "${oursBranch}" to ${theirsLabel} (${theirsCommit.slice(0, 7)}).`,
    };
  }

  // Compute changed files on each branch relative to baseCommit (to detect multi-side turn merges & touched sessions)
  const [oursChangedPaths, theirsChangedPaths, oursCommitTs, theirsCommitTs] = await Promise.all([
    baseCommit
      ? repo.git.diffNameStatus(baseCommit, oursCommit).then((list) => list.map((f) => f.path))
      : repo.git.listTreeFiles(oursCommit, "projects"),
    baseCommit
      ? repo.git.diffNameStatus(baseCommit, theirsCommit).then((list) => list.map((f) => f.path))
      : repo.git.listTreeFiles(theirsCommit, "projects"),
    repo.git.getCommitTimestamp(oursCommit),
    repo.git.getCommitTimestamp(theirsCommit),
  ]);

  const newerCommitSide: Side =
    (theirsCommitTs ?? 0) > (oursCommitTs ?? 0) ? "theirs" : "ours";

  const oursTurnSessions = new Set<string>();
  const theirsTurnSessions = new Set<string>();
  const allTouchedSessions = new Set<string>();
  const theirsTouchedSessions = new Set<string>();

  for (const path of oursChangedPaths) {
    const parsed = parseSessionRepoPath(path);
    if (!parsed) continue;
    allTouchedSessions.add(parsed.sessionKey);
    if (parsed.section === "turns") {
      oursTurnSessions.add(parsed.sessionKey);
    }
  }
  for (const path of theirsChangedPaths) {
    const parsed = parseSessionRepoPath(path);
    if (!parsed) continue;
    allTouchedSessions.add(parsed.sessionKey);
    theirsTouchedSessions.add(parsed.sessionKey);
    if (parsed.section === "turns") {
      theirsTurnSessions.add(parsed.sessionKey);
    }
  }

  const multiSideTurnSessions = new Set<string>();
  for (const sessionKey of oursTurnSessions) {
    if (theirsTurnSessions.has(sessionKey)) {
      multiSideTurnSessions.add(sessionKey);
    }
  }

  // Cache per-session newer side determination based on meta.yaml updatedAt (tie-break ours)
  const sessionNewerSideCache = new Map<string, Side>();
  const getSessionNewerSide = async (fp: string, slug: string): Promise<Side> => {
    const key = `${fp}/${slug}`;
    const cached = sessionNewerSideCache.get(key);
    if (cached) {
      return cached;
    }
    const metaRel = getSessionMetaRelPath(fp, slug);
    const [oursMetaRaw, theirsMetaRaw] = await Promise.all([
      repo.git.showFileText(oursCommit, metaRel),
      repo.git.showFileText(theirsCommit, metaRel),
    ]);
    const oursMeta = safeParseSessionMeta(oursMetaRaw);
    const theirsMeta = safeParseSessionMeta(theirsMetaRaw);

    let winner: Side;
    if (oursMeta && theirsMeta) {
      winner = isTheirsNewerIso(oursMeta.updatedAt, theirsMeta.updatedAt) ? "theirs" : "ours";
    } else if (theirsMeta && !oursMeta) {
      winner = "theirs";
    } else if (oursMeta && !theirsMeta) {
      winner = "ours";
    } else {
      winner = newerCommitSide;
    }

    sessionNewerSideCache.set(key, winner);
    return winner;
  };

  const createdFiles: string[] = [];
  const resolutions: ReconcileFileResolution[] = [];
  const conflictSessions = new Set<string>();

  const writeResolvedBytes = (repoRelPath: string, bytes: Uint8Array): void => {
    if (dryRun) {
      return;
    }
    const absPath = toRepoAbsPath(repo.paths, repoRelPath);
    if (!existsSync(absPath)) {
      createdFiles.push(absPath);
    }
    mkdirSync(dirname(absPath), { recursive: true });
    writeFileSync(absPath, bytes);
  };

  const writeResolvedText = (repoRelPath: string, text: string): void => {
    writeResolvedBytes(repoRelPath, new TextEncoder().encode(text));
  };

  const removeResolvedPath = (repoRelPath: string): void => {
    if (dryRun) {
      return;
    }
    const absPath = toRepoAbsPath(repo.paths, repoRelPath);
    if (existsSync(absPath)) {
      rmSync(absPath, { force: true });
    }
  };

  try {
    const mergeRes = await repo.git.mergeNoCommit(theirsCommit, {
      allowUnrelatedHistories: baseCommit === null,
    });

    if (!mergeRes.ok && !mergeRes.conflicted) {
      const detail = mergeRes.stderr.trim() || mergeRes.stdout.trim() || `exit ${mergeRes.exitCode}`;
      throw new Error(`git merge --no-commit --no-ff ${theirsRef} failed: ${detail}`);
    }

    const conflictedFiles = mergeRes.conflicted ? await repo.git.listConflictedFiles() : [];

    for (const relPath of conflictedFiles) {
      const [oursBytes, theirsBytes] = await Promise.all([
        repo.git.readIndexStage(2, relPath),
        repo.git.readIndexStage(3, relPath),
      ]);

      // 1. huma.json (RepoConfig)
      if (relPath === "huma.json") {
        const oursObj = safeParseJsonObject(decodeUtf8(oursBytes));
        const theirsObj = safeParseJsonObject(decodeUtf8(theirsBytes));
        const oursCfg = oursObj ? RepoConfigSchema.safeParse(oursObj) : null;
        const theirsCfg = theirsObj ? RepoConfigSchema.safeParse(theirsObj) : null;

        const higherSchemaVersion = Math.max(
          typeof oursObj?.schemaVersion === "number" ? oursObj.schemaVersion : HUMA_SCHEMA_VERSION,
          typeof theirsObj?.schemaVersion === "number" ? theirsObj.schemaVersion : HUMA_SCHEMA_VERSION,
        );

        let mergedJson: Record<string, unknown>;
        if (oursCfg?.success && theirsCfg?.success) {
          const baseMerged: RepoConfig = {
            schemaVersion: HUMA_SCHEMA_VERSION,
            blobThresholdBytes: oursCfg.data.blobThresholdBytes,
            createdAt: earlierIso(oursCfg.data.createdAt, theirsCfg.data.createdAt),
          };
          mergedJson =
            higherSchemaVersion === HUMA_SCHEMA_VERSION
              ? RepoConfigSchema.parse(baseMerged)
              : { ...baseMerged, schemaVersion: higherSchemaVersion };
        } else if (oursCfg?.success) {
          mergedJson =
            higherSchemaVersion === HUMA_SCHEMA_VERSION
              ? oursCfg.data
              : { ...oursCfg.data, schemaVersion: higherSchemaVersion };
        } else if (theirsCfg?.success) {
          mergedJson =
            higherSchemaVersion === HUMA_SCHEMA_VERSION
              ? theirsCfg.data
              : { ...theirsCfg.data, schemaVersion: higherSchemaVersion };
        } else {
          const fallback = oursObj ?? theirsObj ?? {
            schemaVersion: higherSchemaVersion,
            createdAt: new Date().toISOString(),
          };
          mergedJson = { ...fallback, schemaVersion: higherSchemaVersion };
        }

        writeResolvedText(relPath, `${JSON.stringify(mergedJson, null, 2)}\n`);
        resolutions.push({
          path: relPath,
          kind: "repo_config",
          chosenSide: "synthesized",
          detail: `Merged huma.json (schemaVersion=${higherSchemaVersion}, earliest createdAt, preserved ours blobThresholdBytes)`,
        });
        continue;
      }

      // 2. projects/<fp>/project.yaml (ProjectMeta)
      const projectFp = parseProjectMetaPath(relPath);
      if (projectFp) {
        const oursMeta = safeParseProjectMeta(decodeUtf8(oursBytes));
        const theirsMeta = safeParseProjectMeta(decodeUtf8(theirsBytes));

        if (oursMeta && theirsMeta) {
          const theirsNewer = isTheirsNewerIso(oursMeta.updatedAt, theirsMeta.updatedAt);
          const newer = theirsNewer ? theirsMeta : oursMeta;
          const older = theirsNewer ? oursMeta : theirsMeta;
          const harnesses = Array.from(
            new Set<HarnessType>([...oursMeta.harnesses, ...theirsMeta.harnesses]),
          ).sort();

          const merged = ProjectMetaSchema.parse({
            schemaVersion: HUMA_SCHEMA_VERSION,
            fingerprint: oursMeta.fingerprint,
            name: newer.name,
            kind: newer.kind,
            gitRootCommit: newer.gitRootCommit ?? older.gitRootCommit,
            gitRemoteUrl: newer.gitRemoteUrl ?? older.gitRemoteUrl,
            harnesses,
            createdAt: earlierIso(oursMeta.createdAt, theirsMeta.createdAt),
            updatedAt: laterIso(oursMeta.updatedAt, theirsMeta.updatedAt),
          });
          writeResolvedText(relPath, stringifyYaml(merged));
          resolutions.push({
            path: relPath,
            kind: "project_meta",
            chosenSide: "synthesized",
            detail: `Merged project.yaml for "${projectFp}" (union harnesses=[${harnesses.join(", ")}], latest updatedAt)`,
          });
        } else if (oursMeta) {
          writeResolvedText(relPath, stringifyYaml(oursMeta));
          resolutions.push({
            path: relPath,
            kind: "project_meta",
            chosenSide: "ours",
            detail: `Kept ours project.yaml for "${projectFp}"`,
          });
        } else if (theirsMeta) {
          writeResolvedText(relPath, stringifyYaml(theirsMeta));
          resolutions.push({
            path: relPath,
            kind: "project_meta",
            chosenSide: "theirs",
            detail: `Kept theirs project.yaml for "${projectFp}"`,
          });
        } else {
          const fallbackBytes =
            (newerCommitSide === "theirs" ? theirsBytes : oursBytes) ?? oursBytes ?? theirsBytes;
          if (fallbackBytes) {
            writeResolvedBytes(relPath, fallbackBytes);
          } else {
            removeResolvedPath(relPath);
          }
          resolutions.push({
            path: relPath,
            kind: "project_meta",
            chosenSide: newerCommitSide,
            detail: `Resolved malformed project.yaml using ${newerCommitSide}`,
          });
        }
        continue;
      }

      // 3-6. Session files under projects/<fp>/sessions/<slug>/...
      const parsedSession = parseSessionRepoPath(relPath);
      if (parsedSession) {
        const { projectFingerprint: fp, sessionSlug: slug, sessionKey, section } = parsedSession;
        conflictSessions.add(sessionKey);
        allTouchedSessions.add(sessionKey);

        // 3. meta.yaml (SessionMeta)
        if (section === "meta.yaml" && parsedSession.subPath === "") {
          const oursMeta = safeParseSessionMeta(decodeUtf8(oursBytes));
          const theirsMeta = safeParseSessionMeta(decodeUtf8(theirsBytes));

          if (oursMeta && theirsMeta) {
            const theirsNewer = isTheirsNewerIso(oursMeta.updatedAt, theirsMeta.updatedAt);
            const newer = theirsNewer ? theirsMeta : oursMeta;
            const older = theirsNewer ? oursMeta : theirsMeta;
            const tags = Array.from(new Set([...oursMeta.tags, ...theirsMeta.tags])).sort();
            const mergedMetadata =
              oursMeta.metadata || theirsMeta.metadata
                ? { ...(older.metadata ?? {}), ...(newer.metadata ?? {}) }
                : undefined;

            const merged = SessionMetaSchema.parse({
              schemaVersion: HUMA_SCHEMA_VERSION,
              id: oursMeta.id,
              slug: oursMeta.slug,
              title: newer.title,
              sourceHarness: newer.sourceHarness,
              sourceConversationId:
                newer.sourceConversationId ?? older.sourceConversationId,
              sourceDevice: newer.sourceDevice,
              codeCommitSha: newer.codeCommitSha ?? older.codeCommitSha,
              codeBranch: newer.codeBranch ?? older.codeBranch,
              tags,
              ...(mergedMetadata ? { metadata: mergedMetadata } : {}),
              createdAt: earlierIso(oursMeta.createdAt, theirsMeta.createdAt),
              updatedAt: laterIso(oursMeta.updatedAt, theirsMeta.updatedAt),
            });

            writeResolvedText(relPath, stringifyYaml(merged));
            resolutions.push({
              path: relPath,
              kind: "session_meta",
              chosenSide: "synthesized",
              sessionKey,
              detail: `Merged meta.yaml (tags union=${tags.length}, title/device/code from ${theirsNewer ? "theirs" : "ours"})`,
            });
          } else if (oursMeta) {
            writeResolvedText(relPath, stringifyYaml(oursMeta));
            resolutions.push({
              path: relPath,
              kind: "session_meta",
              chosenSide: "ours",
              sessionKey,
              detail: "Preserved ours meta.yaml",
            });
          } else if (theirsMeta) {
            writeResolvedText(relPath, stringifyYaml(theirsMeta));
            resolutions.push({
              path: relPath,
              kind: "session_meta",
              chosenSide: "theirs",
              sessionKey,
              detail: "Preserved theirs meta.yaml",
            });
          } else {
            const winner = await getSessionNewerSide(fp, slug);
            const chosenBytes =
              (winner === "theirs" ? theirsBytes : oursBytes) ?? oursBytes ?? theirsBytes;
            if (chosenBytes) {
              writeResolvedBytes(relPath, chosenBytes);
            } else {
              removeResolvedPath(relPath);
            }
            resolutions.push({
              path: relPath,
              kind: "session_meta",
              chosenSide: winner,
              sessionKey,
              detail: `Resolved meta.yaml keeping ${winner}`,
            });
          }
          continue;
        }

        // 4. context.md
        if (section === "context.md" && parsedSession.subPath === "") {
          const oursText = decodeUtf8(oursBytes) ?? "";
          const theirsText = decodeUtf8(theirsBytes) ?? "";
          const oursTrim = oursText.trim();
          const theirsTrim = theirsText.trim();

          if (!oursTrim && !theirsTrim) {
            writeResolvedText(relPath, "");
            resolutions.push({
              path: relPath,
              kind: "session_context",
              chosenSide: "ours",
              sessionKey,
              detail: "Both context.md sides empty",
            });
          } else if (!oursTrim) {
            writeResolvedText(relPath, theirsText);
            resolutions.push({
              path: relPath,
              kind: "session_context",
              chosenSide: "theirs",
              sessionKey,
              detail: "Kept non-empty theirs context.md",
            });
          } else if (!theirsTrim) {
            writeResolvedText(relPath, oursText);
            resolutions.push({
              path: relPath,
              kind: "session_context",
              chosenSide: "ours",
              sessionKey,
              detail: "Kept non-empty ours context.md",
            });
          } else if (oursTrim === theirsTrim) {
            writeResolvedText(relPath, oursText);
            resolutions.push({
              path: relPath,
              kind: "session_context",
              chosenSide: "ours",
              sessionKey,
              detail: "Normalized identical context.md content",
            });
          } else {
            const winner = await getSessionNewerSide(fp, slug);
            const winnerText = winner === "theirs" ? theirsText : oursText;
            const loserRefLabel = winner === "theirs" ? oursBranch : theirsLabel;
            const loserShortSha = (winner === "theirs" ? oursCommit : theirsCommit).slice(0, 7);
            const mergedNote = `<!-- merged-from: ${loserRefLabel} (${loserShortSha}) -->`;
            const resolvedContext = winnerText.includes(mergedNote)
              ? `${winnerText.trimEnd()}\n`
              : `${winnerText.trimEnd()}\n\n${mergedNote}\n`;

            writeResolvedText(relPath, resolvedContext);
            resolutions.push({
              path: relPath,
              kind: "session_context",
              chosenSide: "synthesized",
              sessionKey,
              detail: `Kept newer ${winner} context.md with merged-from provenance note`,
            });
          }
          continue;
        }

        // 5. artifacts/* (including .huma-native/*, .db, .pb, .huma-blob.json)
        if (section === "artifacts" && parsedSession.subPath.length > 0) {
          const winner = await getSessionNewerSide(fp, slug);
          const winnerCommit = winner === "theirs" ? theirsCommit : oursCommit;
          const winnerBytes = winner === "theirs" ? theirsBytes : oursBytes;
          const isPointer = relPath.endsWith(BLOB_POINTER_SUFFIX);
          const oppositeRelPath = isPointer
            ? relPath.slice(0, -BLOB_POINTER_SUFFIX.length)
            : `${relPath}${BLOB_POINTER_SUFFIX}`;

          let removedOppositePath: string | undefined;

          if (winnerBytes !== null) {
            writeResolvedBytes(relPath, winnerBytes);

            // RC-4 invariant: inline file and .huma-blob.json MUST NEVER coexist
            const oppositeAbs = toRepoAbsPath(repo.paths, oppositeRelPath);
            if (existsSync(oppositeAbs)) {
              const oppositeOnWinner = await repo.git.showFileBytes(winnerCommit, oppositeRelPath);
              if (oppositeOnWinner === null || isPointer) {
                removeResolvedPath(oppositeRelPath);
                removedOppositePath = oppositeRelPath;
              }
            }

            resolutions.push({
              path: relPath,
              kind: "session_artifact",
              chosenSide: winner,
              sessionKey,
              detail: removedOppositePath
                ? `Kept ${winner} artifact (removed stale opposite ${posix.basename(removedOppositePath)})`
                : `Kept ${winner} artifact snapshot`,
              ...(removedOppositePath ? { removedOppositePath } : {}),
            });
          } else {
            // Winning side deleted this file (e.g. artifact crossed blob threshold and switched representation)
            removeResolvedPath(relPath);
            const oppositeOnWinner = await repo.git.showFileBytes(winnerCommit, oppositeRelPath);
            if (oppositeOnWinner !== null) {
              writeResolvedBytes(oppositeRelPath, oppositeOnWinner);
            }
            resolutions.push({
              path: relPath,
              kind: "session_artifact",
              chosenSide: winner,
              sessionKey,
              detail:
                oppositeOnWinner !== null
                  ? `Removed superseded ${posix.basename(relPath)} in favor of ${winner} ${posix.basename(oppositeRelPath)}`
                  : `Applied ${winner} artifact deletion`,
              removedOppositePath: relPath,
            });
          }
          continue;
        }

        // 6. turns/*.json
        if (section === "turns" && parsedSession.subPath.endsWith(".json")) {
          if (oursBytes !== null) {
            writeResolvedBytes(relPath, oursBytes);
            resolutions.push({
              path: relPath,
              kind: "session_turn",
              chosenSide: "ours",
              sessionKey,
              detail: `Kept ours turn file ${parsedSession.subPath} on deterministic filename collision`,
            });
          } else if (theirsBytes !== null) {
            writeResolvedBytes(relPath, theirsBytes);
            resolutions.push({
              path: relPath,
              kind: "session_turn",
              chosenSide: "theirs",
              sessionKey,
              detail: `Preserved theirs turn file ${parsedSession.subPath}`,
            });
          } else {
            removeResolvedPath(relPath);
            resolutions.push({
              path: relPath,
              kind: "session_turn",
              chosenSide: "ours",
              sessionKey,
              detail: `Removed turn file ${parsedSession.subPath}`,
            });
          }
          continue;
        }
      }

      // 7. Unknown / binary / other conflicted file: deterministically keep newer-commit side
      const winnerBytes = newerCommitSide === "theirs" ? theirsBytes : oursBytes;
      if (winnerBytes !== null) {
        writeResolvedBytes(relPath, winnerBytes);
        resolutions.push({
          path: relPath,
          kind: "other",
          chosenSide: newerCommitSide,
          detail: `Kept ${newerCommitSide} version (newer commit timestamp)`,
        });
      } else {
        removeResolvedPath(relPath);
        resolutions.push({
          path: relPath,
          kind: "other",
          chosenSide: newerCommitSide,
          detail: `Applied ${newerCommitSide} deletion (newer commit timestamp)`,
        });
      }
    }

    // Post-conflict RC-4 sweep: catch non-conflicting Add/Add threshold crossings where one side
    // added an inline artifact `<name>` and the other side added `<name>.huma-blob.json`.
    const alreadyHandledOpposite = new Set<string>(
      resolutions
        .map((r) => r.removedOppositePath)
        .filter((p): p is string => typeof p === "string"),
    );

    for (const sessionKey of Array.from(allTouchedSessions).sort()) {
      const slashIdx = sessionKey.indexOf("/");
      if (slashIdx === -1) continue;
      const fp = sessionKey.slice(0, slashIdx);
      const slug = sessionKey.slice(slashIdx + 1);
      const artifactsRelDir = getSessionArtifactsRelDir(fp, slug);
      const artifactsAbsDir = toRepoAbsPath(repo.paths, artifactsRelDir);
      if (!existsSync(artifactsAbsDir)) {
        continue;
      }

      const files = listFilesRecursivePosix(artifactsAbsDir);
      const fileSet = new Set<string>(files);

      for (const relArt of files) {
        if (!relArt.endsWith(BLOB_POINTER_SUFFIX)) {
          continue;
        }
        const directArt = relArt.slice(0, -BLOB_POINTER_SUFFIX.length);
        if (!fileSet.has(directArt)) {
          continue;
        }

        const directRepoRel = posix.join(artifactsRelDir, directArt);
        const pointerRepoRel = posix.join(artifactsRelDir, relArt);
        if (
          alreadyHandledOpposite.has(directRepoRel) ||
          alreadyHandledOpposite.has(pointerRepoRel)
        ) {
          continue;
        }

        const winner = await getSessionNewerSide(fp, slug);
        const winnerCommit = winner === "theirs" ? theirsCommit : oursCommit;
        const [winnerHasPointer, winnerHasDirect] = await Promise.all([
          repo.git.showFileBytes(winnerCommit, pointerRepoRel).then((b) => b !== null),
          repo.git.showFileBytes(winnerCommit, directRepoRel).then((b) => b !== null),
        ]);

        // If winner has direct (and not pointer), remove pointer; otherwise prefer pointer and remove direct.
        const keepDirect = winnerHasDirect && !winnerHasPointer;
        const keepPath = keepDirect ? directRepoRel : pointerRepoRel;
        const dropPath = keepDirect ? pointerRepoRel : directRepoRel;

        removeResolvedPath(dropPath);
        alreadyHandledOpposite.add(dropPath);
        conflictSessions.add(sessionKey);
        resolutions.push({
          path: keepPath,
          kind: "session_artifact",
          chosenSide: winner,
          sessionKey,
          detail: `Enforced RC-4 exclusivity: kept ${winner} ${posix.basename(keepPath)} and removed duplicate ${posix.basename(dropPath)}`,
          removedOppositePath: dropPath,
        });
      }
    }

    // Sessions needing a MergeRecord: any session with resolved conflicts OR multi-side turn merge
    const mergeRecordSessionKeys = Array.from(
      new Set<string>([...conflictSessions, ...multiSideTurnSessions]),
    ).sort();

    const sessionsTouched = Array.from(
      new Set<string>([...theirsTouchedSessions, ...conflictSessions, ...multiSideTurnSessions]),
    ).sort();

    if (dryRun) {
      return {
        status: "dry_run",
        merged: false,
        skippedDirty: false,
        dryRun: true,
        oursBranch,
        oursCommit,
        theirsRef,
        theirsCommit,
        baseCommit,
        mergeCommit: null,
        shortSha: null,
        conflictsDetected: conflictedFiles.length,
        conflictsResolved: resolutions.length,
        resolutions,
        sessionsTouched,
        mergeRecordsWritten: [],
        message: `Dry run: ${theirsLabel} (${theirsCommit.slice(0, 7)}) can merge into "${oursBranch}" with ${resolutions.length} auto-resolved conflict(s) across ${sessionsTouched.length} session(s).`,
      };
    }

    // Write validated MergeRecord JSON files for sessions touched by conflicts or multi-side turn merges
    const mergeRecordsWritten: string[] = [];
    const mergedAt = new Date().toISOString();
    const tsPrefix = formatMergeFilenameTimestamp(mergedAt);

    for (const sessionKey of mergeRecordSessionKeys) {
      const slashIdx = sessionKey.indexOf("/");
      if (slashIdx === -1) continue;
      const fp = sessionKey.slice(0, slashIdx);
      const slug = sessionKey.slice(slashIdx + 1);

      const metaAbs = toRepoAbsPath(repo.paths, getSessionMetaRelPath(fp, slug));
      if (!existsSync(metaAbs)) {
        continue;
      }

      const sessionResolutions = resolutions.filter((r) => r.sessionKey === sessionKey);
      const isMultiSideTurns = multiSideTurnSessions.has(sessionKey);
      const sessionPrefix = `projects/${fp}/sessions/${slug}/`;
      const conflictsResolvedRecords: MergeConflictResolution[] = sessionResolutions.map((r) => ({
        topic: r.path.startsWith(sessionPrefix) ? r.path.slice(sessionPrefix.length) : r.path,
        resolution: r.detail,
        chosenSide: r.chosenSide,
      }));

      const recordShortId = shortHash(
        `${oursCommit}:${theirsCommit}:${sessionKey}:${mergedAt}`,
        8,
      );
      const recordFilename = `${tsPrefix}_${recordShortId}.json`;
      const recordRelPath = posix.join(getSessionMergesRelDir(fp, slug), recordFilename);

      const summaryParts: string[] = [];
      if (conflictsResolvedRecords.length > 0) {
        summaryParts.push(`${conflictsResolvedRecords.length} conflict(s) auto-resolved`);
      }
      if (isMultiSideTurns) {
        summaryParts.push("concurrent turns combined losslessly");
      }
      if (summaryParts.length === 0) {
        summaryParts.push("structural merge completed");
      }

      const record = MergeRecordSchema.parse({
        schemaVersion: HUMA_SCHEMA_VERSION,
        id: `merge_${recordShortId}`,
        mergedAt,
        baseCommit: baseCommit ?? ZERO_SHA,
        oursBranch,
        oursCommit,
        theirsBranch: theirsLabel,
        theirsCommit,
        strategy: "structural",
        llmProvider: null,
        conflictsResolved: conflictsResolvedRecords,
        summary: `Structural 3-way merge of ${theirsLabel} (${theirsCommit.slice(0, 7)}) into ${oursBranch} (${oursCommit.slice(0, 7)}): ${summaryParts.join(", ")}.`,
      });

      writeResolvedText(recordRelPath, `${JSON.stringify(record, null, 2)}\n`);
      mergeRecordsWritten.push(recordRelPath);
    }

    // Stage all resolved files & merge records, verify zero remaining unmerged entries
    await repo.git.stageAll();
    const remainingConflicts = await repo.git.listConflictedFiles();
    if (remainingConflicts.length > 0) {
      throw new Error(
        `Unresolved merge conflicts remained after structural resolution: ${remainingConflicts.join(", ")}`,
      );
    }

    const config = repo.loadConfig();
    const subject =
      options?.commitMessage?.trim() ||
      `huma: auto-merge ${theirsLabel} (${theirsCommit.slice(0, 7)}) into ${oursBranch}`;
    const trailers = [
      `Huma-Device: ${config.deviceId}`,
      "Huma-Merge-Strategy: structural",
      `Huma-Merge-Theirs: ${theirsCommit}`,
      `Huma-Conflicts-Resolved: ${resolutions.length}`,
    ];
    const fullCommitMessage = `${subject}\n\n${trailers.join("\n")}`;

    const committed = await repo.git.commitMerge(fullCommitMessage);

    const conflictSuffix =
      resolutions.length > 0
        ? `, auto-resolved ${resolutions.length} conflict(s)`
        : "";
    return {
      status: "merged",
      merged: true,
      skippedDirty: false,
      dryRun: false,
      oursBranch,
      oursCommit,
      theirsRef,
      theirsCommit,
      baseCommit,
      mergeCommit: committed.sha,
      shortSha: committed.shortSha,
      conflictsDetected: conflictedFiles.length,
      conflictsResolved: resolutions.length,
      resolutions,
      sessionsTouched,
      mergeRecordsWritten,
      message: `Merged ${theirsLabel} (${theirsCommit.slice(0, 7)}) into "${oursBranch}" (${committed.shortSha})${conflictSuffix}.`,
    };
  } catch (err) {
    await repo.git.abortMerge();
    if (!dryRun) {
      // Entry verified gitStatus.isClean === true, so hard-resetting to oursCommit safely
      // restores any HEAD-tracked files modified/deleted during resolution (e.g. RC-4 sweep)
      // that `git merge --abort` intentionally leaves dirty.
      await repo.git.exec(["reset", "--hard", oursCommit], { allowFailure: true });
    }
    for (const filePath of createdFiles) {
      try {
        if (existsSync(filePath)) {
          rmSync(filePath, { force: true });
        }
      } catch {
        // best-effort cleanup
      }
    }
    throw err;
  } finally {
    if (dryRun) {
      await repo.git.abortMerge();
    }
  }
}
