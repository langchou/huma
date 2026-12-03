import { existsSync, readdirSync, statSync } from "node:fs";
import { join } from "node:path";
import {
  type BranchInfo,
  getSessionMetaRelPath,
  GLOBAL_PROJECT_FINGERPRINT,
  type HarnessType,
  type HistoricalSessionSnapshot,
  type ImportSessionResult,
  isMacOsTccProtectedPath,
  type LightweightSessionRecord,
  type ProjectIdentity,
  resolveProjectIdentity,
  toRepoAbsPath,
  type HumaRepository,
} from "@huma/core";
import {
  CLI_SUMMARIES_PROTO_FILENAME,
  DESKTOP_SUMMARIES_PROTO_FILENAME,
} from "./antigravity/native-mirror.ts";
import { readConversationRawSummaryBlob } from "./antigravity/summary-db.ts";
import type { AdapterRegistry } from "./registry.ts";
import {
  DEFAULT_MAX_ARTIFACT_BYTES,
  DEFAULT_MAX_FULL_TRANSCRIPT_BYTES,
  filterTriagedArtifacts,
  isJunkDirectoryName,
  type ResolvedTriagePolicy,
  resolveTriagePolicy,
  type TriagePolicy,
} from "./triage.ts";
import type {
  HarnessAdapter,
  RawHarnessSessionSummary,
  RestoreSessionOptions,
  RestoreSessionResult,
} from "./types.ts";

export type LiveSyncState = "untracked" | "modified" | "synced";

export interface LiveSessionStatus {
  summary: RawHarnessSessionSummary;
  projectFingerprint: string;
  projectName: string;
  syncState: LiveSyncState;
  trackedSlug: string | null;
  trackedTurnCount: number;
  trackedUpdatedAt: string | null;
}

export interface DiscoverLiveSessionsOptions {
  cwd?: string;
  projectFingerprint?: string;
  all?: boolean;
  harness?: HarnessType;
  /** Optional round-robin subset of harnesses to scan (respects disabled harnesses). */
  harnesses?: HarnessType[];
  /** Optional cooperative sleep (ms) between harnesses and every 8 sessions to keep background scans low-impact. */
  yieldMs?: number;
  includeSubagents?: boolean;
  /** Include harnesses explicitly disabled (`enabled: false`) in `~/.huma/config.json` (default: `false`). */
  includeDisabled?: boolean;
}

export interface IngestLiveSessionsOptions extends DiscoverLiveSessionsOptions {
  conversationId?: string;
  includeToolResults?: boolean;
  includeSystemMessages?: boolean;
  /** Force re-exporting and re-ingesting sessions even when they appear unchanged. */
  forceReingest?: boolean;
  /** Cap newly changed/untracked sessions ingested in a single wave (`0` or omitted = unlimited). */
  maxSessions?: number;
  /** Include bloated `.huma-native/<harness>/transcript_full.jsonl` files (or set HUMA_SYNC_FULL_TRANSCRIPT=1). */
  includeFullTranscript?: boolean;
  /** Include non-essential artifacts exceeding `maxArtifactBytes`. */
  includeLargeArtifacts?: boolean;
  /** Override non-essential artifact size cap in bytes (default 10 MiB / HUMA_MAX_ARTIFACT_BYTES). */
  maxArtifactBytes?: number;
  /** Optional full content triage policy override. */
  triagePolicy?: TriagePolicy;
}

export interface IngestLiveSessionsResult {
  imported: ImportSessionResult[];
  created: number;
  updated: number;
  unchanged: number;
  totalTurnsAdded: number;
  totalArtifactsWritten: number;
  artifactsSkipped: number;
  /** Remaining eligible sessions deferred to subsequent waves when `maxSessions` cap was hit. */
  deferred?: number;
  /** True when ingestion stopped early due to `maxSessions` wave cap. */
  truncatedByWaveCap?: boolean;
}

async function cooperativeYield(yieldMs: number): Promise<void> {
  if (yieldMs <= 0) {
    return;
  }
  await new Promise<void>((resolveTimer) => {
    setTimeout(resolveTimer, yieldMs);
  });
}

function resolveDisabledHarnesses(
  repo: HumaRepository,
  options?: Pick<DiscoverLiveSessionsOptions, "harness" | "includeDisabled">,
): Set<HarnessType> {
  const disabled = new Set<HarnessType>();
  if (!repo.isInitialized() || options?.includeDisabled || options?.harness) {
    return disabled;
  }
  const config = repo.loadConfig();
  for (const [id, entry] of Object.entries(config.harnesses)) {
    if (entry?.enabled === false) {
      disabled.add(id as HarnessType);
    }
  }
  return disabled;
}

export async function discoverLiveSessions(
  registry: AdapterRegistry,
  repo: HumaRepository,
  options?: DiscoverLiveSessionsOptions,
): Promise<LiveSessionStatus[]> {
  const targetIdentity =
    !options?.all && !options?.projectFingerprint && options?.cwd
      ? await resolveProjectIdentity(options.cwd)
      : null;
  const filterFingerprint = options?.all
    ? null
    : (options?.projectFingerprint ?? targetIdentity?.fingerprint ?? null);

  const identityCache = new Map<string, ProjectIdentity>();
  const resolveCached = async (projectPath: string | null): Promise<ProjectIdentity> => {
    const key = projectPath ?? "__GLOBAL__";
    const cached = identityCache.get(key);
    if (cached) {
      return cached;
    }
    const id = await resolveProjectIdentity(projectPath);
    identityCache.set(key, id);
    return id;
  };

  const disabledHarnesses = resolveDisabledHarnesses(repo, options);
  const harnessSubset =
    options?.harnesses && options.harnesses.length > 0 ? new Set(options.harnesses) : null;
  const yieldMs =
    typeof options?.yieldMs === "number" && Number.isFinite(options.yieldMs) && options.yieldMs > 0
      ? Math.floor(options.yieldMs)
      : 0;

  const adapters = registry.list().filter((adapter) => {
    if (options?.harness && adapter.id !== options.harness) {
      return false;
    }
    if (harnessSubset && !harnessSubset.has(adapter.id)) {
      return false;
    }
    if (disabledHarnesses.has(adapter.id)) {
      return false;
    }
    return typeof adapter.listSessions === "function";
  });

  // Pre-index all tracked sessions once (reads only meta.yaml + turn counts, O(N) instead of O(N^2 * T))
  const trackedByProjectSource = new Map<string, LightweightSessionRecord>();
  const trackedBySource = new Map<string, LightweightSessionRecord>();
  const projectNameCache = new Map<string, string>();
  if (repo.isInitialized()) {
    for (const proj of repo.listProjects()) {
      projectNameCache.set(proj.meta.fingerprint, proj.meta.name);
    }
    for (const rec of repo.listSessionIndex({ all: true })) {
      const convId = rec.meta.sourceConversationId;
      if (!convId) continue;
      const projKey = `${rec.projectFingerprint}\0${rec.meta.sourceHarness}\0${convId}`;
      if (!trackedByProjectSource.has(projKey)) {
        trackedByProjectSource.set(projKey, rec);
      }
      const globalKey = `${rec.meta.sourceHarness}\0${convId}`;
      if (!trackedBySource.has(globalKey)) {
        trackedBySource.set(globalKey, rec);
      }
    }
  }

  const results: LiveSessionStatus[] = [];

  for (let adapterIdx = 0; adapterIdx < adapters.length; adapterIdx += 1) {
    const adapter = adapters[adapterIdx]!;
    if (yieldMs > 0 && adapterIdx > 0) {
      await cooperativeYield(yieldMs);
    }

    const detection = await adapter.detect();
    if (!detection.detected || !adapter.listSessions) {
      continue;
    }

    const rawSessions = await adapter.listSessions({
      includeSubagents: options?.includeSubagents,
    });

    for (let sessIdx = 0; sessIdx < rawSessions.length; sessIdx += 1) {
      if (yieldMs > 0 && sessIdx > 0 && sessIdx % 8 === 0) {
        await cooperativeYield(yieldMs);
      }
      const summary = rawSessions[sessIdx]!;
      const identity = await resolveCached(summary.projectPath);
      let effectiveFingerprint = identity.fingerprint;
      let effectiveProjectName = identity.name;

      let tracked: LightweightSessionRecord | null = repo.isInitialized()
        ? (trackedByProjectSource.get(
            `${identity.fingerprint}\0${adapter.id}\0${summary.conversationId}`,
          ) ?? null)
        : null;

      // If the session's recorded local directory no longer exists (e.g. directory renamed)
      // or sits in a macOS TCC-protected folder (never probe via existsSync!),
      // map back to an already-tracked project for this (sourceHarness, sourceConversationId).
      if (
        !tracked &&
        repo.isInitialized() &&
        summary.projectPath &&
        (isMacOsTccProtectedPath(summary.projectPath) || !existsSync(summary.projectPath))
      ) {
        const relocated =
          trackedBySource.get(`${adapter.id}\0${summary.conversationId}`) ?? null;
        if (relocated) {
          tracked = relocated;
          effectiveFingerprint = relocated.projectFingerprint;
          effectiveProjectName =
            projectNameCache.get(relocated.projectFingerprint) ?? relocated.projectFingerprint;
        }
      }

      if (filterFingerprint && effectiveFingerprint !== filterFingerprint) {
        continue;
      }

      let syncState: LiveSyncState = "untracked";
      if (tracked) {
        const liveMs = Date.parse(summary.updatedAt);
        const trackedMs = Date.parse(tracked.meta.updatedAt);
        if (!Number.isNaN(liveMs) && !Number.isNaN(trackedMs) && liveMs > trackedMs + 1000) {
          syncState = "modified";
        } else {
          syncState = "synced";
        }
      }

      results.push({
        summary,
        projectFingerprint: effectiveFingerprint,
        projectName: effectiveProjectName,
        syncState,
        trackedSlug: tracked?.meta.slug ?? null,
        trackedTurnCount: tracked?.turnCount ?? 0,
        trackedUpdatedAt: tracked?.meta.updatedAt ?? null,
      });
    }
  }

  return results.sort((a, b) => b.summary.updatedAt.localeCompare(a.summary.updatedAt));
}

function resolveAntigravityBaseDir(
  adapter: HarnessAdapter,
  harness: HarnessType,
  conversationId?: string,
): string | null {
  if (harness === "antigravity") {
    const withResolver = adapter as {
      resolveConversationBaseDir?: (id: string) => string;
      antigravityDir?: unknown;
    };
    if (conversationId && typeof withResolver.resolveConversationBaseDir === "function") {
      return withResolver.resolveConversationBaseDir(conversationId);
    }
    if (typeof withResolver.antigravityDir === "string") {
      return withResolver.antigravityDir;
    }
  }
  if (
    harness === "agy-cli" &&
    "agyCliDir" in adapter &&
    typeof (adapter as { agyCliDir?: unknown }).agyCliDir === "string"
  ) {
    return (adapter as { agyCliDir: string }).agyCliDir;
  }
  return null;
}

/**
 * Checks whether `brain/<convId>` or any non-hidden, non-junk user artifact inside it
 * was modified after `metaMtimeMs` (catches direct edits to e.g. `design.md` that do not
 * bump `conversation_summaries.db`).
 */
function hasNewerBrainUserEntry(brainConvDir: string, metaMtimeMs: number): boolean {
  if (!existsSync(brainConvDir)) {
    return false;
  }
  try {
    if (statSync(brainConvDir).mtimeMs > metaMtimeMs) {
      return true;
    }
  } catch {
    return true;
  }

  const walk = (dir: string): boolean => {
    let entries;
    try {
      entries = readdirSync(dir, { withFileTypes: true });
    } catch {
      return true;
    }
    for (const entry of entries) {
      if (entry.name.startsWith(".") || entry.name.endsWith(".metadata.json")) {
        continue;
      }
      if (entry.isDirectory() && isJunkDirectoryName(entry.name)) {
        continue;
      }
      const absPath = join(dir, entry.name);
      try {
        if (statSync(absPath).mtimeMs > metaMtimeMs) {
          return true;
        }
      } catch {
        return true;
      }
      if (entry.isDirectory() && walk(absPath)) {
        return true;
      }
    }
    return false;
  };

  return walk(brainConvDir);
}

/**
 * Determines whether a tracked live session is provably unchanged so `ingestLiveSessions` can
 * skip expensive `adapter.exportSession()` parsing and binary mirror reads.
 *
 * Conservative guards ensure active/same-second edits, policy/env opt-ins, brain artifact edits,
 * and missing primary `.db`/`.pb` native mirrors are never skipped.
 */
function canFastSkipUnchangedSession(
  repo: HumaRepository,
  adapter: HarnessAdapter,
  item: LiveSessionStatus,
  resolvedPolicy: ResolvedTriagePolicy,
  options?: IngestLiveSessionsOptions,
): boolean {
  if (
    options?.forceReingest ||
    options?.includeFullTranscript ||
    options?.includeLargeArtifacts ||
    options?.includeToolResults ||
    options?.includeSystemMessages ||
    options?.triagePolicy !== undefined ||
    options?.maxArtifactBytes !== undefined ||
    resolvedPolicy.includeFullTranscript ||
    resolvedPolicy.includeLargeArtifacts ||
    resolvedPolicy.maxArtifactBytes !== DEFAULT_MAX_ARTIFACT_BYTES ||
    resolvedPolicy.maxFullTranscriptBytes !== DEFAULT_MAX_FULL_TRANSCRIPT_BYTES
  ) {
    return false;
  }

  if (item.syncState !== "synced" || !item.trackedSlug || !item.trackedUpdatedAt) {
    return false;
  }

  if (item.trackedTurnCount <= 0 && item.summary.hasTranscript) {
    return false;
  }

  const liveMs = Date.parse(item.summary.updatedAt);
  const trackedMs = Date.parse(item.trackedUpdatedAt);
  if (Number.isNaN(liveMs) || Number.isNaN(trackedMs)) {
    return false;
  }

  // Never fast-skip if live session timestamp is even slightly newer than tracked timestamp
  if (liveMs > trackedMs) {
    return false;
  }

  // Never fast-skip sessions modified within the last 3 seconds (active chats or rapid test edits)
  if (liveMs > Date.now() - 3_000) {
    return false;
  }

  const metaAbsPath = toRepoAbsPath(
    repo.paths,
    getSessionMetaRelPath(item.projectFingerprint, item.trackedSlug),
  );
  let metaMtimeMs: number;
  try {
    metaMtimeMs = statSync(metaAbsPath).mtimeMs;
  } catch {
    return false;
  }

  // For Antigravity / agy-cli, verify primary `.db`/`.pb` mirror presence and live file mtimes on disk
  // (catches v0.2.2 summary-only -> v0.2.3 .db upgrades, direct transcript/WAL edits, and brain artifact edits)
  if (item.summary.harness === "antigravity" || item.summary.harness === "agy-cli") {
    const baseDir = resolveAntigravityBaseDir(
      adapter,
      item.summary.harness,
      item.summary.conversationId,
    );
    if (baseDir) {
      const trackedArtifacts = repo.listSessionArtifacts(
        item.projectFingerprint,
        item.trackedSlug,
      );
      const convId = item.summary.conversationId;
      const pbPath = join(baseDir, "conversations", `${convId}.pb`);
      const dbPath = join(baseDir, "conversations", `${convId}.db`);
      const dbWalPath = `${dbPath}-wal`;
      const annotationsPath = join(baseDir, "annotations", `${convId}.pbtxt`);
      const brainConvDir = join(baseDir, "brain", convId);
      const transcriptPath = join(brainConvDir, ".system_generated", "logs", "transcript.jsonl");

      const hasDiskDb = existsSync(dbPath);
      const hasDiskPb = existsSync(pbPath);

      if (hasDiskDb) {
        const hasTrackedDb = trackedArtifacts.some(
          (a) =>
            a.startsWith(".huma-native/") &&
            (a.endsWith("/conversation.db") || a.endsWith("/conversation.db.huma-blob.json")),
        );
        if (!hasTrackedDb) {
          return false;
        }
      } else if (hasDiskPb) {
        const hasTrackedPb = trackedArtifacts.some(
          (a) =>
            a.startsWith(".huma-native/") &&
            (a.endsWith("/conversation.pb") || a.endsWith("/conversation.pb.huma-blob.json")),
        );
        if (!hasTrackedPb) {
          return false;
        }
      }

      if ((hasDiskDb || hasDiskPb) && existsSync(annotationsPath)) {
        const hasTrackedAnnotations = trackedArtifacts.some(
          (a) =>
            a.startsWith(".huma-native/") &&
            (a.endsWith("/annotations.pbtxt") || a.endsWith("/annotations.pbtxt.huma-blob.json")),
        );
        if (!hasTrackedAnnotations) {
          return false;
        }
      }

      if (hasDiskDb || hasDiskPb) {
        const hasTrackedRawSummary = trackedArtifacts.some(
          (a) =>
            a.startsWith(".huma-native/") &&
            (a.endsWith("/raw_summary.pb") || a.endsWith("/raw_summary.pb.huma-blob.json")),
        );
        if (
          !hasTrackedRawSummary &&
          (existsSync(join(baseDir, DESKTOP_SUMMARIES_PROTO_FILENAME)) ||
            existsSync(join(baseDir, CLI_SUMMARIES_PROTO_FILENAME))) &&
          readConversationRawSummaryBlob(baseDir, convId) !== null
        ) {
          return false;
        }
      }

      for (const candidatePath of [transcriptPath, pbPath, dbPath, dbWalPath, annotationsPath]) {
        if (existsSync(candidatePath)) {
          try {
            if (statSync(candidatePath).mtimeMs > metaMtimeMs) {
              return false;
            }
          } catch {
            return false;
          }
        }
      }

      if (hasNewerBrainUserEntry(brainConvDir, metaMtimeMs)) {
        return false;
      }
    }
  }

  return true;
}

export async function ingestLiveSessions(
  registry: AdapterRegistry,
  repo: HumaRepository,
  options?: IngestLiveSessionsOptions,
): Promise<IngestLiveSessionsResult> {
  repo.ensureInitialized();

  const disabledHarnesses = resolveDisabledHarnesses(repo, options);

  const live = await discoverLiveSessions(registry, repo, {
    cwd: options?.cwd,
    projectFingerprint: options?.projectFingerprint,
    all: options?.all || Boolean(options?.conversationId),
    harness: options?.harness,
    harnesses: options?.harnesses,
    yieldMs: options?.yieldMs,
    includeSubagents: options?.includeSubagents,
    includeDisabled: options?.includeDisabled,
  });

  let candidates = live.filter(
    (item) =>
      !disabledHarnesses.has(item.summary.harness) &&
      (item.summary.hasTranscript || item.summary.hasNativeStore),
  );
  if (options?.conversationId) {
    const needle = options.conversationId.trim();
    candidates = candidates.filter(
      (item) =>
        item.summary.conversationId === needle ||
        (needle.length >= 6 && item.summary.conversationId.startsWith(needle)),
    );
    if (candidates.length === 0) {
      throw new Error(`No live harness conversation matched "${options.conversationId}".`);
    }
  }

  const effectiveTriagePolicy: TriagePolicy = {
    ...options?.triagePolicy,
    ...(options?.includeFullTranscript !== undefined
      ? { includeFullTranscript: options.includeFullTranscript }
      : {}),
    ...(options?.includeLargeArtifacts !== undefined
      ? { includeLargeArtifacts: options.includeLargeArtifacts }
      : {}),
    ...(options?.maxArtifactBytes !== undefined
      ? { maxArtifactBytes: options.maxArtifactBytes }
      : {}),
  };
  const resolvedTriagePolicy = resolveTriagePolicy(effectiveTriagePolicy);

  const maxSessions =
    typeof options?.maxSessions === "number" &&
    Number.isFinite(options.maxSessions) &&
    options.maxSessions > 0
      ? Math.floor(options.maxSessions)
      : 0;
  const yieldMs =
    typeof options?.yieldMs === "number" && Number.isFinite(options.yieldMs) && options.yieldMs > 0
      ? Math.floor(options.yieldMs)
      : 0;

  const imported: ImportSessionResult[] = [];
  let created = 0;
  let updated = 0;
  let unchanged = 0;
  let totalTurnsAdded = 0;
  let totalArtifactsWritten = 0;
  let artifactsSkipped = 0;
  let waveProcessed = 0;
  let deferred = 0;

  for (const item of candidates) {
    if (disabledHarnesses.has(item.summary.harness)) {
      continue;
    }
    const adapter = registry.get(item.summary.harness);
    if (!adapter?.exportSession) {
      continue;
    }

    if (canFastSkipUnchangedSession(repo, adapter, item, resolvedTriagePolicy, options)) {
      unchanged += 1;
      continue;
    }

    if (maxSessions > 0 && waveProcessed >= maxSessions) {
      deferred += 1;
      continue;
    }

    if (yieldMs > 0 && waveProcessed > 0 && waveProcessed % 8 === 0) {
      await cooperativeYield(yieldMs);
    }

    const exported = await adapter.exportSession(item.summary.conversationId, {
      includeToolResults: options?.includeToolResults,
      includeSystemMessages: options?.includeSystemMessages,
    });

    const triaged = filterTriagedArtifacts(exported.artifacts, effectiveTriagePolicy);
    artifactsSkipped += triaged.skipped.length;

    const result = await repo.importSession({
      cwd: exported.projectPath,
      projectFingerprint: exported.projectPath ? undefined : GLOBAL_PROJECT_FINGERPRINT,
      title: exported.meta.title,
      sourceHarness: exported.meta.sourceHarness,
      sourceConversationId: exported.meta.sourceConversationId,
      tags: exported.meta.tags,
      metadata: exported.meta.metadata,
      createdAt: exported.meta.createdAt,
      updatedAt: exported.meta.updatedAt,
      turns: exported.turns,
      artifacts: triaged.included,
      contextMarkdown: exported.contextMarkdown,
    });

    imported.push(result);
    waveProcessed += 1;
    if (result.action === "created") created += 1;
    else if (result.action === "updated") updated += 1;
    else unchanged += 1;

    totalTurnsAdded += result.turnsAdded;
    totalArtifactsWritten += result.artifactsWritten;
  }

  return {
    imported,
    created,
    updated,
    unchanged,
    totalTurnsAdded,
    totalArtifactsWritten,
    artifactsSkipped,
    ...(deferred > 0 ? { deferred, truncatedByWaveCap: true } : {}),
  };
}

export type CheckoutActionResult =
  | {
      kind: "branch_switched";
      branch: BranchInfo;
      sessionsOnBranch: number;
    }
  | {
      kind: "session_restored";
      snapshot: HistoricalSessionSnapshot;
      restore: RestoreSessionResult;
    };

export interface CheckoutSessionOptions {
  target: string;
  cwd?: string;
  projectFingerprint?: string;
  sessionSlug?: string;
  to?: HarnessType | "handoff";
  mode?: RestoreSessionOptions["mode"];
  model?: string;
  projectId?: string;
  outDir?: string;
  dryRun?: boolean;
  noPrompt?: boolean;
  force?: boolean;
  /**
   * Optional on-demand blob fetcher invoked when the resolved snapshot has missing
   * `.huma-blob.json` payloads (e.g. checking out a session from a `device/*` remote branch).
   * Returns `true` if one or more missing blobs were downloaded so the snapshot should be reloaded.
   */
  fetchMissingBlobs?: (commitSha: string, snapshot: HistoricalSessionSnapshot) => Promise<boolean>;
}

function buildGenericLaunchHint(
  targetHarness: HarnessType | "handoff",
  handoffPath: string,
  targetProjectPath?: string | null,
): string {
  const quoted = JSON.stringify(handoffPath);
  const cdPrefix = targetProjectPath ? `cd ${JSON.stringify(targetProjectPath)} && ` : "";
  switch (targetHarness) {
    case "claude-code":
      return `${cdPrefix}claude "Read ${handoffPath} and continue the restored session."`;
    case "codex":
      return `${cdPrefix}codex "Read ${handoffPath} and continue the restored session."`;
    case "gemini-cli":
      return `${cdPrefix}gemini -i "Read ${handoffPath} and continue the restored session."`;
    case "pi":
      return `${cdPrefix}pi "Read ${handoffPath} and continue the restored session."`;
    case "pi-desktop":
      return `Open ${handoffPath} in Pi Desktop to continue.`;
    case "workbuddy":
      return `Open ${handoffPath} in WorkBuddy to continue.`;
    case "antigravity":
    case "agy-cli":
      return `${cdPrefix}agy -i "$(cat ${quoted})"`;
    case "kimi": {
      const workDirFlag = targetProjectPath
        ? ` --work-dir ${JSON.stringify(targetProjectPath)}`
        : "";
      return `${cdPrefix}kimi${workDirFlag} --prompt "Read ${handoffPath} and continue the restored session."`;
    }
    case "zcode":
      return `${cdPrefix}zcode -p "Read ${handoffPath} and continue the restored session."`;
    case "opencode":
      return `${cdPrefix}opencode "Read ${handoffPath} and continue the restored session."`;
    case "cursor":
      return `${cdPrefix}cursor-agent "Read ${handoffPath} and continue the restored session."`;
    case "cline":
      return `${cdPrefix}cline "Read ${handoffPath} and continue the restored session."`;
    case "droid":
      return `${cdPrefix}droid "Read ${handoffPath} and continue the restored session."`;
    case "grok":
      return `${cdPrefix}grok "Read ${handoffPath} and continue the restored session."`;
    case "qoder":
      return `${cdPrefix}qodercli "Read ${handoffPath} and continue the restored session."`;
    case "qoder-cn":
      return `${cdPrefix}qoderclicn "Read ${handoffPath} and continue the restored session."`;
    case "omp":
      return `${cdPrefix}omp "Read ${handoffPath} and continue the restored session."`;
    case "codebuddy":
      return `${cdPrefix}codebuddy "Read ${handoffPath} and continue the restored session."`;
    case "dsh":
      return `${cdPrefix}dsh "Read ${handoffPath} and continue the restored session."`;
    case "hermes":
      return `${cdPrefix}hermes "Read ${handoffPath} and continue the restored session."`;
    case "devin":
      return `${cdPrefix}devin "Read ${handoffPath} and continue the restored session."`;
    case "minimax-code":
      return `${cdPrefix}mcode "Read ${handoffPath} and continue the restored session."`;
    case "dim":
      return `${cdPrefix}dima "Read ${handoffPath} and continue the restored session."`;
    default:
      return `Open ${handoffPath} in your AI coding harness to continue.`;
  }
}

async function resolveSessionSnapshotAtRef(
  repo: HumaRepository,
  ref: string,
  slugOrId: string,
  preferredProjectFingerprint?: string,
): Promise<HistoricalSessionSnapshot> {
  const allAtRef = await repo.listSessionsAtRef(ref);
  const findIn = (list: typeof allAtRef) =>
    list.find((s) => s.meta.slug === slugOrId) ??
    list.find((s) => s.meta.sourceConversationId === slugOrId) ??
    list.find((s) => s.meta.id === slugOrId) ??
    list.find(
      (s) =>
        slugOrId.length >= 6 &&
        ((s.meta.sourceConversationId && s.meta.sourceConversationId.startsWith(slugOrId)) ||
          s.meta.id.startsWith(slugOrId)),
    );

  const preferredList = preferredProjectFingerprint
    ? allAtRef.filter((s) => s.projectFingerprint === preferredProjectFingerprint)
    : [];

  const match = findIn(preferredList) ?? findIn(allAtRef);
  if (!match) {
    throw new Error(`Session "${slugOrId}" not found at ref "${ref}".`);
  }

  const snapshot = await repo.getSessionAtRef(ref, match.projectFingerprint, match.meta.slug);
  if (!snapshot) {
    throw new Error(
      `Failed to load session "${match.meta.slug}" in project "${match.projectFingerprint}" at ref "${ref}".`,
    );
  }
  return snapshot;
}

export async function checkoutRefOrSession(
  registry: AdapterRegistry,
  repo: HumaRepository,
  options: CheckoutSessionOptions,
): Promise<CheckoutActionResult> {
  repo.ensureInitialized();

  const preferredIdentity =
    !options.projectFingerprint && options.cwd
      ? await resolveProjectIdentity(options.cwd)
      : null;
  const preferredFp = options.projectFingerprint ?? preferredIdentity?.fingerprint;

  let snapshot: HistoricalSessionSnapshot | null = null;
  const rawTarget = options.target.trim();

  // Case 1: Explicit <ref>:<sessionSlug> syntax
  const colonIdx = rawTarget.indexOf(":");
  if (colonIdx > 0 && !options.sessionSlug) {
    const refPart = rawTarget.slice(0, colonIdx);
    const slugPart = rawTarget.slice(colonIdx + 1);
    snapshot = await resolveSessionSnapshotAtRef(repo, refPart, slugPart, preferredFp);
  }
  // Case 2: Explicit --session <slug> paired with <ref>
  else if (options.sessionSlug) {
    snapshot = await resolveSessionSnapshotAtRef(repo, rawTarget, options.sessionSlug, preferredFp);
  } else {
    // Case 3: Check if target matches an existing session slug/ID at HEAD
    const directSession = repo.findSessionAcrossProjects(rawTarget, preferredFp);
    if (directSession) {
      snapshot = await repo.getSessionAtRef(
        "HEAD",
        directSession.projectFingerprint,
        directSession.meta.slug,
      );
    } else {
      // Case 4: Target is a Git ref (branch, checkpoint, or commit SHA)
      const resolvedCommit = await repo.resolveRef(rawTarget);
      const branches = await repo.listBranches();
      const isLocalBranch = branches.some((b) => b.name === rawTarget);

      // If no restore target requested and it's a local branch, switch branches directly
      if (isLocalBranch && !options.to && !options.mode && !options.outDir) {
        const branch = await repo.switchBranch(rawTarget);
        const sessionsOnBranch = repo.listSessions({
          projectFingerprint: preferredFp,
          all: !preferredFp,
        }).length;
        return {
          kind: "branch_switched",
          branch,
          sessionsOnBranch,
        };
      }

      // Otherwise restore the session at that historical ref
      const sessionsAtRef = await repo.listSessionsAtRef(resolvedCommit, preferredFp);
      const fallbackAll =
        sessionsAtRef.length > 0 ? sessionsAtRef : await repo.listSessionsAtRef(resolvedCommit);

      if (fallbackAll.length === 0) {
        throw new Error(`No sessions found at ref "${rawTarget}".`);
      }
      if (fallbackAll.length > 1) {
        const choices = fallbackAll.map((s) => `${rawTarget}:${s.meta.slug}`).join(", ");
        throw new Error(
          `Multiple sessions exist at "${rawTarget}". Specify one with --session <slug> or <ref>:<slug> (available: ${choices}).`,
        );
      }

      const only = fallbackAll[0]!;
      snapshot = await repo.getSessionAtRef(rawTarget, only.projectFingerprint, only.meta.slug);
    }
  }

  if (!snapshot) {
    throw new Error(`Could not resolve session or ref "${rawTarget}".`);
  }

  // On-demand fetch missing blobs from remote before restoring (e.g. sessions on diverged device/* branches)
  if (
    options.fetchMissingBlobs &&
    snapshot.artifacts.some((a) => a.missingBlob)
  ) {
    const fetched = await options.fetchMissingBlobs(snapshot.commitSha, snapshot);
    if (fetched) {
      const reloaded = await repo.getSessionAtRef(
        snapshot.commitSha,
        snapshot.projectFingerprint,
        snapshot.meta.slug,
      );
      if (reloaded) {
        snapshot = {
          ...reloaded,
          ref: snapshot.ref,
        };
      }
    }
  }

  const targetHarness = options.to ?? snapshot.meta.sourceHarness;
  const targetProjectPath =
    preferredIdentity?.rootPath ??
    repo.loadDevicePaths().projects[snapshot.projectFingerprint]?.primaryPath ??
    options.cwd ??
    null;

  if (targetHarness !== "handoff") {
    const adapter = registry.get(targetHarness);
    if (adapter?.restoreSession) {
      const restore = await adapter.restoreSession(snapshot, {
        paths: repo.paths,
        targetProjectPath,
        mode: options.mode,
        model: options.model,
        projectId: options.projectId,
        outDir: options.outDir,
        dryRun: options.dryRun,
        noPrompt: options.noPrompt,
        force: options.force,
      });
      return { kind: "session_restored", snapshot, restore };
    }
  }

  // Universal cross-harness / handoff fallback
  const handoffBundle = repo.materializeHandoff(snapshot, {
    outDir: options.outDir,
    targetHarness,
  });
  const launchCommand = buildGenericLaunchHint(
    targetHarness,
    handoffBundle.handoffPath,
    targetProjectPath,
  );

  return {
    kind: "session_restored",
    snapshot,
    restore: {
      harness: targetHarness,
      mode: "handoff",
      handoffBundle,
      launchCommand,
      instructions: [
        `Materialized portable handoff bundle for "${targetHarness}" at: ${handoffBundle.handoffPath}`,
        `Continue with: ${launchCommand}`,
      ].join("\n"),
    },
  };
}
