import {
  appendFileSync,
  closeSync,
  existsSync,
  type FSWatcher,
  mkdirSync,
  openSync,
  watch,
} from "node:fs";
import { dirname, resolve } from "node:path";
import { type AdapterRegistry, ingestLiveSessions } from "@huma/adapters";
import {
  clearDaemonPid,
  type DaemonPhase,
  type DaemonState,
  type DaemonStatusReport,
  type DaemonSyncSummary,
  DEFAULT_DAEMON_IDLE_SECONDS,
  getDaemonStatus,
  type HumaPaths,
  type HumaRepository,
  isProcessAlive,
  readDaemonControl,
  readDaemonState,
  stopDaemonProcess,
  updateDaemonControl,
  writeDaemonPid,
  writeDaemonState,
} from "@huma/core";
import { listConfiguredRemotes, syncWithRemote } from "@huma/storage";

export const DEFAULT_PERIODIC_PULL_INTERVAL_MS = 5 * 60 * 1000;

export interface HumaInvocation {
  readonly executablePath: string;
  readonly scriptPath: string | null;
  readonly argv: readonly string[];
  readonly isCompiledBinary: boolean;
}

export function resolveHumaInvocation(options?: {
  execPath?: string;
  entryScript?: string;
}): HumaInvocation {
  const executablePath = options?.execPath ?? process.execPath;
  const rawArg1 = options?.entryScript !== undefined ? options.entryScript : process.argv[1];
  const isCompiledBinary =
    !rawArg1 ||
    rawArg1.startsWith("/$bunfs/") ||
    rawArg1.startsWith("B:/~BUN/") ||
    rawArg1.startsWith("b:/~bun/") ||
    !/\.(?:ts|tsx|js|mjs|cjs)$/i.test(rawArg1);

  if (isCompiledBinary) {
    return {
      executablePath,
      scriptPath: null,
      argv: [executablePath],
      isCompiledBinary: true,
    };
  }

  const resolvedScript = resolve(rawArg1);
  return {
    executablePath,
    scriptPath: resolvedScript,
    argv: [executablePath, resolvedScript],
    isCompiledBinary: false,
  };
}

export interface LocalSnapshotResult {
  at: string;
  ingestedCreated: number;
  ingestedUpdated: number;
  turnsAdded: number;
  artifactsWritten: number;
  committed: boolean;
  commitSha: string | null;
  trackedSessionsCount: number;
}

export interface RemoteUploadResult {
  remoteName: string | null;
  pushed: boolean;
  pulled: boolean;
  diverged: boolean;
  deviceBranchCreated?: string;
}

export interface DaemonTickOptions {
  remoteName?: string | null;
  autoPush?: boolean;
  rcloneBin?: string;
  skipRemoteUpload?: boolean;
}

export interface DaemonLoopOptions extends DaemonTickOptions {
  intervalMs: number;
  debounceMs?: number;
  idleSeconds?: number;
  periodicPullIntervalMs?: number;
  getSystemIdleSeconds?: () => Promise<number | null>;
  now?: () => number;
  signal?: AbortSignal;
}

export interface StartDetachedDaemonOptions {
  humaHome: string;
  harnessHome?: string;
  intervalMs: number;
  idleSeconds?: number;
  remoteName?: string | null;
  autoPush: boolean;
  entryScript?: string;
}

export interface UploadEligibilityInput {
  paused: boolean;
  autoPush: boolean;
  hasRemote: boolean;
  pendingUploadCommits: number;
  periodicPullDue: boolean;
  idleSeconds: number;
  harnessQuietSeconds: number;
  systemIdleSeconds: number | null;
  forceSyncNow?: boolean;
}

export interface UploadEligibilityResult {
  shouldUpload: boolean;
  reason:
    | "sync_now"
    | "paused"
    | "disabled_or_no_remote"
    | "nothing_pending"
    | "immediate_mode"
    | "idle_ready"
    | "waiting_for_harness_quiet"
    | "waiting_for_idle";
}

export interface DaemonControlResult {
  running: boolean;
  pid: number | null;
  paused: boolean;
  signaled: boolean;
  state: DaemonState | null;
}

export interface DaemonSyncNowResult {
  mode: "daemon" | "direct";
  triggered: boolean;
  completed: boolean;
  pid: number | null;
  summary: DaemonSyncSummary | null;
  state: DaemonState | null;
}

export function parseMacOsHidIdleSeconds(output: string): number | null {
  const match = /"HIDIdleTime"\s*=\s*(\d+)/.exec(output);
  if (!match?.[1]) {
    return null;
  }
  const nanos = Number(match[1]);
  if (!Number.isFinite(nanos) || nanos < 0) {
    return null;
  }
  return nanos / 1e9;
}

export async function getSystemIdleSeconds(options?: {
  platform?: NodeJS.Platform;
  timeoutMs?: number;
}): Promise<number | null> {
  const platform = options?.platform ?? process.platform;
  if (platform !== "darwin") {
    return null;
  }

  const timeoutMs = Math.max(100, options?.timeoutMs ?? 1000);
  let proc: ReturnType<typeof Bun.spawn> | null = null;
  let timer: ReturnType<typeof setTimeout> | null = null;

  try {
    proc = Bun.spawn(["ioreg", "-c", "IOHIDSystem"], {
      stdin: "ignore",
      stdout: "pipe",
      stderr: "ignore",
    });

    const stdoutPromise = new Response(proc.stdout as ReadableStream).text();
    const resultPromise = Promise.all([stdoutPromise, proc.exited]).then(([stdout, exitCode]) =>
      exitCode === 0 ? parseMacOsHidIdleSeconds(stdout) : null,
    );

    const timeoutPromise = new Promise<null>((resolveTimeout) => {
      timer = setTimeout(() => {
        try {
          proc?.kill();
        } catch {
          // ignore
        }
        resolveTimeout(null);
      }, timeoutMs);
    });

    return await Promise.race([resultPromise, timeoutPromise]);
  } catch {
    return null;
  } finally {
    if (timer) {
      clearTimeout(timer);
    }
  }
}

export function evaluateUploadEligibility(
  input: UploadEligibilityInput,
): UploadEligibilityResult {
  if (!input.hasRemote) {
    return { shouldUpload: false, reason: "disabled_or_no_remote" };
  }

  if (input.forceSyncNow) {
    return { shouldUpload: true, reason: "sync_now" };
  }

  if (input.paused) {
    return { shouldUpload: false, reason: "paused" };
  }

  if (!input.autoPush) {
    return { shouldUpload: false, reason: "disabled_or_no_remote" };
  }

  if (input.pendingUploadCommits <= 0 && !input.periodicPullDue) {
    return { shouldUpload: false, reason: "nothing_pending" };
  }

  if (input.idleSeconds <= 0) {
    return { shouldUpload: true, reason: "immediate_mode" };
  }

  const minHarnessQuiet = Math.min(input.idleSeconds, 15);
  if (input.harnessQuietSeconds < minHarnessQuiet) {
    return { shouldUpload: false, reason: "waiting_for_harness_quiet" };
  }

  const systemIsIdle =
    input.systemIdleSeconds !== null && input.systemIdleSeconds >= input.idleSeconds;
  const harnessIsQuietEnough = input.harnessQuietSeconds >= input.idleSeconds;

  if (systemIsIdle || harnessIsQuietEnough) {
    return { shouldUpload: true, reason: "idle_ready" };
  }

  return { shouldUpload: false, reason: "waiting_for_idle" };
}

function appendDaemonLog(logPath: string, level: "INFO" | "WARN" | "ERROR", message: string): void {
  try {
    mkdirSync(dirname(logPath), { recursive: true });
    appendFileSync(logPath, `[${new Date().toISOString()}] [${level}] ${message}\n`, "utf-8");
  } catch {
    // ignore logging failure
  }
}

function resolveTargetRemote(repo: HumaRepository, remoteName?: string | null): string | null {
  const config = repo.loadConfig();
  const remotes = listConfiguredRemotes(repo);
  if (remoteName !== undefined) {
    return remoteName;
  }
  return config.defaultRemote ?? remotes[0]?.name ?? null;
}

function safeCountTrackedSessions(repo: HumaRepository, fallback = 0): number {
  try {
    return repo.listSessions({ all: true }).length;
  } catch {
    return fallback;
  }
}

function sendControlWakeSignal(pid: number): boolean {
  try {
    process.kill(pid, "SIGUSR1");
    return true;
  } catch {
    return false;
  }
}

/**
 * Phase A: Fast local incremental snapshot — ingests only new/updated sessions and commits locally
 * to `~/.huma/repo/` with zero network blocking.
 */
export async function runLocalSnapshotPhase(
  repo: HumaRepository,
  registry: AdapterRegistry,
): Promise<LocalSnapshotResult> {
  const at = new Date().toISOString();
  const ingestion = await ingestLiveSessions(registry, repo, { all: true });

  const commitRes = await repo.commit({
    all: true,
    message:
      ingestion.created > 0 || ingestion.updated > 0
        ? `huma(daemon): auto-snapshot (+${ingestion.totalTurnsAdded} turn(s), ${ingestion.totalArtifactsWritten} artifact(s))`
        : "huma(daemon): auto-snapshot pending session updates",
  });

  const trackedSessionsCount = safeCountTrackedSessions(repo);

  return {
    at,
    ingestedCreated: ingestion.created,
    ingestedUpdated: ingestion.updated,
    turnsAdded: ingestion.totalTurnsAdded,
    artifactsWritten: ingestion.totalArtifactsWritten,
    committed: commitRes.committed,
    commitSha: commitRes.sha,
    trackedSessionsCount,
  };
}

/**
 * Phase B: Remote bidirectional sync (pull + push) to the configured storage backend.
 */
export async function runRemoteUploadPhase(
  repo: HumaRepository,
  options?: Pick<DaemonTickOptions, "remoteName" | "rcloneBin">,
): Promise<RemoteUploadResult> {
  const resolvedRemote = resolveTargetRemote(repo, options?.remoteName);
  if (!resolvedRemote) {
    return {
      remoteName: null,
      pushed: false,
      pulled: false,
      diverged: false,
    };
  }

  const syncRes = await syncWithRemote(repo, {
    remoteName: resolvedRemote,
    autoForkOnDiverge: true,
    rcloneOptions: options?.rcloneBin ? { rcloneBin: options.rcloneBin } : undefined,
  });

  return {
    remoteName: resolvedRemote,
    pulled: syncRes.pull.updated,
    pushed: syncRes.push.updated,
    diverged: syncRes.diverged,
    deviceBranchCreated: syncRes.deviceBranchCreated,
  };
}

export async function runDaemonTick(
  repo: HumaRepository,
  registry: AdapterRegistry,
  options?: DaemonTickOptions,
): Promise<DaemonSyncSummary> {
  const snapshot = await runLocalSnapshotPhase(repo, registry);
  const resolvedRemote = resolveTargetRemote(repo, options?.remoteName);

  let pushed = false;
  let pulled = false;
  let diverged = false;
  let deviceBranchCreated: string | undefined;

  if (options?.autoPush !== false && options?.skipRemoteUpload !== true && resolvedRemote) {
    const upload = await runRemoteUploadPhase(repo, {
      remoteName: resolvedRemote,
      rcloneBin: options?.rcloneBin,
    });
    pulled = upload.pulled;
    pushed = upload.pushed;
    diverged = upload.diverged;
    deviceBranchCreated = upload.deviceBranchCreated;
  }

  return {
    at: snapshot.at,
    ingestedCreated: snapshot.ingestedCreated,
    ingestedUpdated: snapshot.ingestedUpdated,
    turnsAdded: snapshot.turnsAdded,
    artifactsWritten: snapshot.artifactsWritten,
    committed: snapshot.committed,
    commitSha: snapshot.commitSha,
    remoteName: resolvedRemote,
    pushed,
    pulled,
    diverged,
    deviceBranchCreated,
  };
}

export async function runDaemonForeground(
  repo: HumaRepository,
  registry: AdapterRegistry,
  options: DaemonLoopOptions,
): Promise<void> {
  repo.ensureInitialized();
  const paths = repo.paths;
  const nowFn = options.now ?? (() => Date.now());
  const idleReader = options.getSystemIdleSeconds ?? (() => getSystemIdleSeconds());
  const startedAt = new Date(nowFn()).toISOString();
  const intervalMs = Math.max(250, options.intervalMs);
  const debounceMs =
    options.debounceMs ??
    (intervalMs < 5000 ? Math.min(800, Math.floor(intervalMs * 0.5)) : 2500);
  const idleSeconds = Math.max(0, options.idleSeconds ?? DEFAULT_DAEMON_IDLE_SECONDS);
  const periodicPullIntervalMs =
    options.periodicPullIntervalMs ??
    (idleSeconds <= 0 ? 0 : DEFAULT_PERIODIC_PULL_INTERVAL_MS);

  const existing = getDaemonStatus(paths);
  if (existing.running && existing.pid !== process.pid) {
    throw new Error(`huma daemon is already running (PID ${existing.pid}).`);
  }

  const prev = readDaemonState(paths);
  const initialControl = readDaemonControl(paths);
  const initialRemote = resolveTargetRemote(repo, options.remoteName);
  const initialSessionsCount = safeCountTrackedSessions(repo, prev?.trackedSessionsCount ?? 0);

  let pendingUploadCommits =
    prev?.pendingUploadCommits ?? (prev?.pendingUpload ? 1 : 0);
  let lastFsActivityAt = prev?.lastActivityAt ? Date.parse(prev.lastActivityAt) : 0;
  if (!Number.isFinite(lastFsActivityAt)) {
    lastFsActivityAt = 0;
  }
  let lastUploadAtMs = prev?.lastUploadAt ? Date.parse(prev.lastUploadAt) : nowFn();
  if (!Number.isFinite(lastUploadAtMs)) {
    lastUploadAtMs = nowFn();
  }
  let lastHandledSyncNowNonce: string | null =
    prev?.lastSyncNowNonce ?? initialControl.syncNowNonce ?? null;

  let state: DaemonState = writeDaemonState(paths, {
    status: "running",
    pid: process.pid,
    startedAt,
    stoppedAt: null,
    intervalMs,
    remoteName: initialRemote,
    autoPush: options.autoPush !== false,
    totalTicks: prev?.totalTicks ?? 0,
    totalCommits: prev?.totalCommits ?? 0,
    totalSyncs: prev?.totalSyncs ?? 0,
    lastTickAt: prev?.lastTickAt ?? null,
    lastSync: prev?.lastSync ?? null,
    lastError: null,
    phase: initialControl.paused ? "paused" : "idle",
    paused: initialControl.paused,
    idleSeconds,
    pendingUpload: pendingUploadCommits > 0,
    pendingUploadCommits,
    lastActivityAt: lastFsActivityAt > 0 ? new Date(lastFsActivityAt).toISOString() : null,
    lastUploadAt: prev?.lastUploadAt ?? null,
    trackedSessionsCount: initialSessionsCount,
    lastSyncNowNonce: lastHandledSyncNowNonce,
  });

  writeDaemonPid(paths, process.pid);
  appendDaemonLog(
    paths.daemonLogPath,
    "INFO",
    `huma daemon started (pid=${process.pid}, intervalMs=${intervalMs}, idleSeconds=${idleSeconds}, remote=${state.remoteName ?? "none"}, autoPush=${state.autoPush}, paused=${state.paused})`,
  );

  let ticking = false;
  let queuedTrigger: string | null = null;
  let queuedRunPhaseA = false;
  let queuedForceSyncNow = false;
  let queuedSyncNowNonce: string | null = null;
  let stopping = false;
  let debounceTimer: ReturnType<typeof setTimeout> | null = null;
  let idleUploadTimer: ReturnType<typeof setTimeout> | null = null;
  let lastActivityStateWriteAt = 0;
  const watchers: FSWatcher[] = [];

  const persistState = (patch: Partial<DaemonState>): DaemonState => {
    state = writeDaemonState(paths, { ...state, ...patch });
    return state;
  };

  const clearIdleUploadTimer = () => {
    if (idleUploadTimer) {
      clearTimeout(idleUploadTimer);
      idleUploadTimer = null;
    }
  };

  const scheduleIdleUploadCheck = () => {
    clearIdleUploadTimer();
    if (stopping || state.paused || !state.autoPush || idleSeconds <= 0) {
      return;
    }
    const targetRemote = resolveTargetRemote(repo, options.remoteName);
    if (!targetRemote || pendingUploadCommits <= 0) {
      return;
    }

    const nowMs = nowFn();
    const elapsedQuietMs = lastFsActivityAt > 0 ? Math.max(0, nowMs - lastFsActivityAt) : idleSeconds * 1000;
    const minQuietMs = Math.min(idleSeconds, 15) * 1000;
    const fullQuietMs = idleSeconds * 1000;

    let delayMs: number;
    if (elapsedQuietMs < minQuietMs) {
      delayMs = Math.max(120, minQuietMs - elapsedQuietMs + 60);
    } else if (elapsedQuietMs < fullQuietMs) {
      delayMs = Math.max(200, Math.min(5000, fullQuietMs - elapsedQuietMs + 60));
    } else {
      delayMs = 100;
    }

    idleUploadTimer = setTimeout(() => {
      idleUploadTimer = null;
      void executeCycle("idle-check", { runPhaseA: false });
    }, delayMs);
  };

  const syncControlState = (): {
    forceSyncNow: boolean;
    syncNowNonce: string | null;
    resumedFromPause: boolean;
  } => {
    const control = readDaemonControl(paths);
    let resumedFromPause = false;

    if (control.paused !== state.paused) {
      resumedFromPause = state.paused && !control.paused;
      const nextPhase: DaemonPhase = control.paused
        ? "paused"
        : state.lastError
          ? "error"
          : "idle";
      persistState({
        paused: control.paused,
        phase: nextPhase,
      });
      appendDaemonLog(
        paths.daemonLogPath,
        "INFO",
        control.paused ? "huma daemon paused via control file" : "huma daemon resumed via control file",
      );
      if (control.paused) {
        clearIdleUploadTimer();
      } else {
        scheduleIdleUploadCheck();
      }
    }

    if (control.syncNowNonce && control.syncNowNonce !== lastHandledSyncNowNonce) {
      lastHandledSyncNowNonce = control.syncNowNonce;
      return {
        forceSyncNow: true,
        syncNowNonce: control.syncNowNonce,
        resumedFromPause,
      };
    }

    return {
      forceSyncNow: false,
      syncNowNonce: null,
      resumedFromPause,
    };
  };

  const executeCycle = async (
    trigger: string,
    cycleOpts?: {
      runPhaseA?: boolean;
      forceSyncNow?: boolean;
      syncNowNonce?: string | null;
    },
  ): Promise<void> => {
    if (stopping) return;

    const controlEvent = syncControlState();
    const forceSyncNow = Boolean(cycleOpts?.forceSyncNow || controlEvent.forceSyncNow);
    const syncNowNonce = cycleOpts?.syncNowNonce ?? controlEvent.syncNowNonce ?? null;
    const runPhaseA = cycleOpts?.runPhaseA ?? true;

    if (state.paused && !forceSyncNow) {
      clearIdleUploadTimer();
      return;
    }

    if (ticking) {
      queuedTrigger = forceSyncNow ? "sync-now" : (queuedTrigger ?? trigger);
      queuedRunPhaseA = queuedRunPhaseA || runPhaseA || forceSyncNow;
      if (forceSyncNow) {
        queuedForceSyncNow = true;
        if (syncNowNonce) {
          queuedSyncNowNonce = syncNowNonce;
        }
      }
      return;
    }

    ticking = true;
    clearIdleUploadTimer();

    try {
      const targetRemote = resolveTargetRemote(repo, options.remoteName);
      let snapshot: LocalSnapshotResult | null = null;

      // Phase A: Fast local incremental ingest + commit (zero network blocking)
      if (runPhaseA || forceSyncNow) {
        persistState({
          phase: "snapshotting",
          remoteName: targetRemote,
        });

        snapshot = await runLocalSnapshotPhase(repo, registry);

        if (snapshot.committed) {
          pendingUploadCommits += 1;
          const nowMs = nowFn();
          // If the commit was discovered by poll/startup (e.g., fs.watch didn't fire or file predated watcher),
          // mark activity timestamp so Phase B respects the quiet window.
          const quietWindowBaseline = Math.max(intervalMs, debounceMs) + 500;
          if (!trigger.startsWith("fs:") && (lastFsActivityAt === 0 || nowMs - lastFsActivityAt > quietWindowBaseline)) {
            lastFsActivityAt = nowMs;
          }
        }

        const postSnapshotPhase: DaemonPhase = state.paused ? "paused" : "idle";
        persistState({
          phase: postSnapshotPhase,
          remoteName: targetRemote,
          totalCommits: state.totalCommits + (snapshot.committed ? 1 : 0),
          pendingUpload: pendingUploadCommits > 0 && Boolean(targetRemote) && state.autoPush,
          pendingUploadCommits,
          lastActivityAt: lastFsActivityAt > 0 ? new Date(lastFsActivityAt).toISOString() : state.lastActivityAt,
          trackedSessionsCount: snapshot.trackedSessionsCount,
        });

        if (snapshot.committed) {
          appendDaemonLog(
            paths.daemonLogPath,
            "INFO",
            `phaseA(${trigger}): +${snapshot.turnsAdded} turns, committed=${snapshot.commitSha?.slice(0, 7) ?? "ok"}, pendingUploads=${pendingUploadCommits}`,
          );
        }
      }

      // Phase B: Idle-time auto-upload (or immediate when idleSeconds === 0 or sync-now)
      const nowMs = nowFn();
      const harnessQuietSeconds =
        lastFsActivityAt > 0 ? Math.max(0, (nowMs - lastFsActivityAt) / 1000) : Number.POSITIVE_INFINITY;
      const periodicPullDue =
        periodicPullIntervalMs <= 0 || nowMs - lastUploadAtMs >= periodicPullIntervalMs;

      let systemIdleSeconds: number | null = null;
      if (
        !forceSyncNow &&
        idleSeconds > 0 &&
        Boolean(targetRemote) &&
        state.autoPush &&
        !state.paused &&
        (pendingUploadCommits > 0 || periodicPullDue) &&
        harnessQuietSeconds >= Math.min(idleSeconds, 15)
      ) {
        systemIdleSeconds = await idleReader();
      }

      const eligibility = evaluateUploadEligibility({
        paused: state.paused,
        autoPush: state.autoPush,
        hasRemote: Boolean(targetRemote),
        pendingUploadCommits,
        periodicPullDue,
        idleSeconds,
        harnessQuietSeconds,
        systemIdleSeconds,
        forceSyncNow,
      });

      let upload: RemoteUploadResult = {
        remoteName: targetRemote,
        pushed: false,
        pulled: false,
        diverged: false,
      };
      let uploadedNow = false;

      if (eligibility.shouldUpload && targetRemote) {
        persistState({
          phase: "uploading",
          remoteName: targetRemote,
        });

        upload = await runRemoteUploadPhase(repo, {
          remoteName: targetRemote,
          rcloneBin: options.rcloneBin,
        });
        uploadedNow = true;
        pendingUploadCommits = 0;
        lastUploadAtMs = nowFn();
      }

      const completedAt = new Date(nowFn()).toISOString();
      const trackedSessionsCount =
        uploadedNow && upload.pulled
          ? safeCountTrackedSessions(repo, snapshot?.trackedSessionsCount ?? state.trackedSessionsCount)
          : (snapshot?.trackedSessionsCount ?? state.trackedSessionsCount);

      const summary: DaemonSyncSummary = {
        at: snapshot?.at ?? completedAt,
        ingestedCreated: snapshot?.ingestedCreated ?? 0,
        ingestedUpdated: snapshot?.ingestedUpdated ?? 0,
        turnsAdded: snapshot?.turnsAdded ?? 0,
        artifactsWritten: snapshot?.artifactsWritten ?? 0,
        committed: snapshot?.committed ?? false,
        commitSha: snapshot?.commitSha ?? null,
        remoteName: targetRemote,
        pushed: upload.pushed,
        pulled: upload.pulled,
        diverged: upload.diverged,
        deviceBranchCreated: upload.deviceBranchCreated,
      };

      const finalPhase: DaemonPhase = state.paused ? "paused" : "idle";
      persistState({
        phase: finalPhase,
        remoteName: targetRemote,
        totalTicks: state.totalTicks + 1,
        totalSyncs: state.totalSyncs + (upload.pushed || upload.pulled ? 1 : 0),
        lastTickAt: completedAt,
        lastSync: snapshot || uploadedNow ? summary : state.lastSync,
        lastError: null,
        pendingUpload: pendingUploadCommits > 0 && Boolean(targetRemote) && state.autoPush,
        pendingUploadCommits,
        lastActivityAt: lastFsActivityAt > 0 ? new Date(lastFsActivityAt).toISOString() : state.lastActivityAt,
        lastUploadAt: uploadedNow ? completedAt : state.lastUploadAt,
        trackedSessionsCount,
        lastSyncNowNonce: syncNowNonce ?? state.lastSyncNowNonce,
      });

      if (uploadedNow && (upload.pushed || upload.pulled || upload.diverged || forceSyncNow)) {
        appendDaemonLog(
          paths.daemonLogPath,
          upload.diverged ? "WARN" : "INFO",
          `phaseB(${trigger}/${eligibility.reason}): pulled=${upload.pulled}, pushed=${upload.pushed}${upload.deviceBranchCreated ? `, forked=${upload.deviceBranchCreated}` : ""}`,
        );
      }
    } catch (err: unknown) {
      const errMsg = err instanceof Error ? err.message : String(err);
      const errAt = new Date(nowFn()).toISOString();
      persistState({
        phase: "error",
        totalTicks: state.totalTicks + 1,
        lastTickAt: errAt,
        lastError: errMsg,
        pendingUpload: pendingUploadCommits > 0 && Boolean(state.remoteName) && state.autoPush,
        pendingUploadCommits,
        lastSyncNowNonce: syncNowNonce ?? state.lastSyncNowNonce,
      });
      appendDaemonLog(paths.daemonLogPath, "ERROR", `tick(${trigger}) failed: ${errMsg}`);
    } finally {
      ticking = false;
      if (!stopping) {
        if (queuedTrigger !== null) {
          const nextTrigger = queuedTrigger;
          const nextRunPhaseA = queuedRunPhaseA;
          const nextForceSyncNow = queuedForceSyncNow;
          const nextNonce = queuedSyncNowNonce;
          queuedTrigger = null;
          queuedRunPhaseA = false;
          queuedForceSyncNow = false;
          queuedSyncNowNonce = null;
          void executeCycle(nextTrigger, {
            runPhaseA: nextRunPhaseA,
            forceSyncNow: nextForceSyncNow,
            syncNowNonce: nextNonce,
          });
        } else {
          scheduleIdleUploadCheck();
        }
      }
    }
  };

  // Attach fs.watch on detected harness directories for low-latency local snapshots
  const { results: detections } = await registry.detectAll();
  for (const det of detections) {
    if (!det.detected || !det.dataDir || !existsSync(det.dataDir)) {
      continue;
    }
    try {
      const w = watch(det.dataDir, { recursive: true }, () => {
        if (stopping) return;
        const eventNow = nowFn();
        lastFsActivityAt = eventNow;

        if (!state.paused && !ticking && eventNow - lastActivityStateWriteAt >= 1000) {
          lastActivityStateWriteAt = eventNow;
          persistState({
            phase: "watching",
            lastActivityAt: new Date(eventNow).toISOString(),
          });
        }

        if (state.paused) return;

        if (debounceTimer) clearTimeout(debounceTimer);
        debounceTimer = setTimeout(() => {
          debounceTimer = null;
          void executeCycle(`fs:${det.harness}`, { runPhaseA: true });
        }, debounceMs);
      });
      w.on("error", () => {
        // Ignore transient watch errors; polling fallback continues
      });
      watchers.push(w);
    } catch {
      // Platform/FS may not support recursive watch; polling timer still runs
    }
  }

  // Listen for SIGUSR1 wakeup signals from `huma daemon pause|resume|sync-now`
  const onControlSignal = () => {
    if (stopping) return;
    const ev = syncControlState();
    if (ev.forceSyncNow) {
      void executeCycle("sync-now", {
        runPhaseA: true,
        forceSyncNow: true,
        syncNowNonce: ev.syncNowNonce,
      });
    } else if (ev.resumedFromPause) {
      void executeCycle("resume", { runPhaseA: true });
    }
  };

  let sigusr1Attached = false;
  try {
    process.on("SIGUSR1", onControlSignal);
    sigusr1Attached = true;
  } catch {
    // SIGUSR1 may not be supported on non-POSIX platforms; polling fallback still reads daemon-control.json
  }

  // Run initial cycle immediately (respecting paused state)
  await executeCycle("startup", { runPhaseA: true });

  // Periodic polling interval
  const pollTimer = setInterval(() => {
    void executeCycle("poll", { runPhaseA: true });
  }, intervalMs);

  await new Promise<void>((resolvePromise) => {
    const shutdown = (signalName: string) => {
      if (stopping) return;
      stopping = true;
      clearInterval(pollTimer);
      clearIdleUploadTimer();
      if (debounceTimer) clearTimeout(debounceTimer);
      if (sigusr1Attached) {
        process.off("SIGUSR1", onControlSignal);
      }
      process.off("SIGTERM", onSigTerm);
      process.off("SIGINT", onSigInt);
      options.signal?.removeEventListener("abort", onAbort);
      for (const w of watchers) {
        try {
          w.close();
        } catch {
          // ignore
        }
      }
      persistState({
        status: "stopped",
        pid: null,
        phase: state.paused ? "paused" : "idle",
        stoppedAt: new Date(nowFn()).toISOString(),
      });
      clearDaemonPid(paths);
      appendDaemonLog(paths.daemonLogPath, "INFO", `huma daemon stopped (${signalName})`);
      resolvePromise();
    };

    const onSigTerm = () => shutdown("SIGTERM");
    const onSigInt = () => shutdown("SIGINT");
    const onAbort = () => shutdown("ABORT");

    if (options.signal?.aborted) {
      shutdown("ABORT");
      return;
    }

    process.once("SIGTERM", onSigTerm);
    process.once("SIGINT", onSigInt);
    options.signal?.addEventListener("abort", onAbort, { once: true });
  });
}

export async function pauseDaemon(
  paths: HumaPaths,
  waitTimeoutMs = 1500,
): Promise<DaemonControlResult> {
  updateDaemonControl(paths, { paused: true });
  const status = getDaemonStatus(paths);

  if (status.running && status.pid !== null) {
    const signaled = sendControlWakeSignal(status.pid);
    const deadline = Date.now() + waitTimeoutMs;
    while (Date.now() < deadline) {
      const current = readDaemonState(paths);
      if (current?.paused) {
        return { running: true, pid: status.pid, paused: true, signaled, state: current };
      }
      if (!isProcessAlive(status.pid)) {
        break;
      }
      await Bun.sleep(40);
    }
    return {
      running: isProcessAlive(status.pid),
      pid: status.pid,
      paused: true,
      signaled,
      state: readDaemonState(paths),
    };
  }

  const prevState = readDaemonState(paths);
  const updatedState = prevState
    ? writeDaemonState(paths, { ...prevState, paused: true, phase: "paused" })
    : null;
  return {
    running: false,
    pid: null,
    paused: true,
    signaled: false,
    state: updatedState,
  };
}

export async function resumeDaemon(
  paths: HumaPaths,
  waitTimeoutMs = 1500,
): Promise<DaemonControlResult> {
  updateDaemonControl(paths, { paused: false });
  const status = getDaemonStatus(paths);

  if (status.running && status.pid !== null) {
    const signaled = sendControlWakeSignal(status.pid);
    const deadline = Date.now() + waitTimeoutMs;
    while (Date.now() < deadline) {
      const current = readDaemonState(paths);
      if (current && !current.paused) {
        return { running: true, pid: status.pid, paused: false, signaled, state: current };
      }
      if (!isProcessAlive(status.pid)) {
        break;
      }
      await Bun.sleep(40);
    }
    return {
      running: isProcessAlive(status.pid),
      pid: status.pid,
      paused: false,
      signaled,
      state: readDaemonState(paths),
    };
  }

  const prevState = readDaemonState(paths);
  const updatedState = prevState
    ? writeDaemonState(paths, { ...prevState, paused: false, phase: "idle" })
    : null;
  return {
    running: false,
    pid: null,
    paused: false,
    signaled: false,
    state: updatedState,
  };
}

export async function triggerDaemonSyncNow(
  repo: HumaRepository,
  registry: AdapterRegistry,
  options?: DaemonTickOptions & { waitTimeoutMs?: number },
): Promise<DaemonSyncNowResult> {
  repo.ensureInitialized();
  const paths = repo.paths;
  const status = getDaemonStatus(paths);

  if (status.running && status.pid !== null) {
    const nonce = `${Date.now()}-${Math.random().toString(36).slice(2, 10)}`;
    updateDaemonControl(paths, {
      syncNowRequestedAt: new Date().toISOString(),
      syncNowNonce: nonce,
    });
    sendControlWakeSignal(status.pid);

    const deadline = Date.now() + (options?.waitTimeoutMs ?? 15_000);
    let completed = false;
    while (Date.now() < deadline) {
      const current = readDaemonState(paths);
      if (current?.lastSyncNowNonce === nonce) {
        completed = true;
        return {
          mode: "daemon",
          triggered: true,
          completed: true,
          pid: status.pid,
          summary: current.lastSync,
          state: current,
        };
      }
      if (!isProcessAlive(status.pid)) {
        break;
      }
      await Bun.sleep(80);
    }

    const latest = readDaemonState(paths);
    return {
      mode: "daemon",
      triggered: true,
      completed,
      pid: status.pid,
      summary: latest?.lastSync ?? null,
      state: latest,
    };
  }

  // Daemon is not running: execute a direct ingest + commit + upload tick
  const summary = await runDaemonTick(repo, registry, options);
  const nowIso = new Date().toISOString();
  const prev = readDaemonState(paths);
  const trackedSessionsCount = safeCountTrackedSessions(repo, prev?.trackedSessionsCount ?? 0);
  const updatedState = writeDaemonState(paths, {
    status: "stopped",
    pid: null,
    startedAt: prev?.startedAt ?? null,
    stoppedAt: prev?.stoppedAt ?? nowIso,
    intervalMs: prev?.intervalMs ?? 30_000,
    remoteName: summary.remoteName,
    autoPush: options?.autoPush !== false,
    totalTicks: (prev?.totalTicks ?? 0) + 1,
    totalCommits: (prev?.totalCommits ?? 0) + (summary.committed ? 1 : 0),
    totalSyncs: (prev?.totalSyncs ?? 0) + (summary.pushed || summary.pulled ? 1 : 0),
    lastTickAt: summary.at,
    lastSync: summary,
    lastError: null,
    phase: prev?.paused ? "paused" : "idle",
    paused: prev?.paused ?? false,
    idleSeconds: prev?.idleSeconds ?? DEFAULT_DAEMON_IDLE_SECONDS,
    pendingUpload: false,
    pendingUploadCommits: 0,
    lastActivityAt: prev?.lastActivityAt ?? null,
    lastUploadAt: summary.remoteName && options?.autoPush !== false ? nowIso : (prev?.lastUploadAt ?? null),
    trackedSessionsCount,
    lastSyncNowNonce: prev?.lastSyncNowNonce ?? null,
  });

  return {
    mode: "direct",
    triggered: true,
    completed: true,
    pid: null,
    summary,
    state: updatedState,
  };
}

export async function startDetachedDaemon(
  repo: HumaRepository,
  options: StartDetachedDaemonOptions,
): Promise<DaemonStatusReport> {
  repo.ensureInitialized();
  const current = getDaemonStatus(repo.paths);
  if (current.running) {
    return current;
  }

  const invocation = resolveHumaInvocation({ entryScript: options.entryScript });

  mkdirSync(dirname(repo.paths.daemonLogPath), { recursive: true });
  const logFd = openSync(repo.paths.daemonLogPath, "a");

  const args = [
    ...invocation.argv,
    "--home",
    options.humaHome,
    ...(options.harnessHome ? ["--harness-home", options.harnessHome] : []),
    "daemon",
    "_run",
    "--interval-ms",
    String(options.intervalMs),
    ...(options.idleSeconds !== undefined ? ["--idle-seconds", String(options.idleSeconds)] : []),
    ...(options.remoteName ? ["--remote", options.remoteName] : []),
    ...(options.autoPush ? [] : ["--no-push"]),
  ];

  const child = Bun.spawn(args, {
    stdin: "ignore",
    stdout: logFd,
    stderr: logFd,
    detached: true,
    env: {
      ...process.env,
      HUMA_HOME: options.humaHome,
      ...(options.harnessHome ? { HUMA_HARNESS_HOME: options.harnessHome } : {}),
    },
  });
  child.unref();
  closeSync(logFd);

  // Wait up to 3s for daemon to write PID file
  const deadline = Date.now() + 3000;
  while (Date.now() < deadline) {
    const status = getDaemonStatus(repo.paths);
    if (status.running) {
      return status;
    }
    await Bun.sleep(60);
  }

  return getDaemonStatus(repo.paths);
}

export { getDaemonStatus, stopDaemonProcess };
