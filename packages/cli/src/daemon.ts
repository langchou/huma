import { appendFileSync, closeSync, existsSync, type FSWatcher, mkdirSync, openSync, watch } from "node:fs";
import { dirname } from "node:path";
import { type AdapterRegistry, ingestLiveSessions } from "@sgit/adapters";
import {
  clearDaemonPid,
  type DaemonState,
  type DaemonStatusReport,
  type DaemonSyncSummary,
  getDaemonStatus,
  readDaemonState,
  type SgitRepository,
  stopDaemonProcess,
  writeDaemonPid,
  writeDaemonState,
} from "@sgit/core";
import { listConfiguredRemotes, syncWithRemote } from "@sgit/storage";

export interface DaemonTickOptions {
  remoteName?: string | null;
  autoPush?: boolean;
  rcloneBin?: string;
}

export interface DaemonLoopOptions extends DaemonTickOptions {
  intervalMs: number;
  debounceMs?: number;
}

export interface StartDetachedDaemonOptions {
  sgitHome: string;
  harnessHome?: string;
  intervalMs: number;
  remoteName?: string | null;
  autoPush: boolean;
  entryScript?: string;
}

function appendDaemonLog(logPath: string, level: "INFO" | "WARN" | "ERROR", message: string): void {
  try {
    mkdirSync(dirname(logPath), { recursive: true });
    appendFileSync(logPath, `[${new Date().toISOString()}] [${level}] ${message}\n`, "utf-8");
  } catch {
    // ignore logging failure
  }
}

export async function runDaemonTick(
  repo: SgitRepository,
  registry: AdapterRegistry,
  options?: DaemonTickOptions,
): Promise<DaemonSyncSummary> {
  const at = new Date().toISOString();
  const config = repo.loadConfig();

  const ingestion = await ingestLiveSessions(registry, repo, { all: true });

  let committed = false;
  let commitSha: string | null = null;

  const commitRes = await repo.commit({
    all: true,
    message:
      ingestion.created > 0 || ingestion.updated > 0
        ? `sgit(daemon): auto-snapshot (+${ingestion.totalTurnsAdded} turn(s), ${ingestion.totalArtifactsWritten} artifact(s))`
        : "sgit(daemon): auto-snapshot pending session updates",
  });
  committed = commitRes.committed;
  commitSha = commitRes.sha;

  // Determine target remote if auto-push/sync enabled
  const remotes = listConfiguredRemotes(repo);
  const resolvedRemote =
    options?.remoteName !== undefined
      ? options.remoteName
      : (config.defaultRemote ?? remotes[0]?.name ?? null);

  let pushed = false;
  let pulled = false;
  let diverged = false;
  let deviceBranchCreated: string | undefined;

  if (options?.autoPush !== false && resolvedRemote) {
    const syncRes = await syncWithRemote(repo, {
      remoteName: resolvedRemote,
      autoForkOnDiverge: true,
      rcloneOptions: options?.rcloneBin ? { rcloneBin: options.rcloneBin } : undefined,
    });
    pulled = syncRes.pull.updated;
    pushed = syncRes.push.updated;
    diverged = syncRes.diverged;
    deviceBranchCreated = syncRes.deviceBranchCreated;
  }

  return {
    at,
    ingestedCreated: ingestion.created,
    ingestedUpdated: ingestion.updated,
    turnsAdded: ingestion.totalTurnsAdded,
    artifactsWritten: ingestion.totalArtifactsWritten,
    committed,
    commitSha,
    remoteName: resolvedRemote,
    pushed,
    pulled,
    diverged,
    deviceBranchCreated,
  };
}

export async function runDaemonForeground(
  repo: SgitRepository,
  registry: AdapterRegistry,
  options: DaemonLoopOptions,
): Promise<void> {
  repo.ensureInitialized();
  const paths = repo.paths;
  const startedAt = new Date().toISOString();
  const intervalMs = Math.max(500, options.intervalMs);
  const debounceMs = options.debounceMs ?? 1200;

  const existing = getDaemonStatus(paths);
  if (existing.running && existing.pid !== process.pid) {
    throw new Error(`sgit daemon is already running (PID ${existing.pid}).`);
  }

  const prev = readDaemonState(paths);
  let state: DaemonState = {
    status: "running",
    pid: process.pid,
    startedAt,
    stoppedAt: null,
    intervalMs,
    remoteName: options.remoteName ?? repo.loadConfig().defaultRemote ?? null,
    autoPush: options.autoPush !== false,
    totalTicks: prev?.totalTicks ?? 0,
    totalCommits: prev?.totalCommits ?? 0,
    totalSyncs: prev?.totalSyncs ?? 0,
    lastTickAt: prev?.lastTickAt ?? null,
    lastSync: prev?.lastSync ?? null,
    lastError: null,
  };

  writeDaemonPid(paths, process.pid);
  writeDaemonState(paths, state);
  appendDaemonLog(
    paths.daemonLogPath,
    "INFO",
    `sgit daemon started (pid=${process.pid}, intervalMs=${intervalMs}, remote=${state.remoteName ?? "none"}, autoPush=${state.autoPush})`,
  );

  let ticking = false;
  let queued = false;
  let stopping = false;
  let debounceTimer: ReturnType<typeof setTimeout> | null = null;
  const watchers: FSWatcher[] = [];

  const executeTick = async (trigger: string): Promise<void> => {
    if (stopping) return;
    if (ticking) {
      queued = true;
      return;
    }
    ticking = true;
    try {
      const summary = await runDaemonTick(repo, registry, options);
      state = {
        ...state,
        totalTicks: state.totalTicks + 1,
        totalCommits: state.totalCommits + (summary.committed ? 1 : 0),
        totalSyncs: state.totalSyncs + (summary.pushed || summary.pulled ? 1 : 0),
        lastTickAt: summary.at,
        lastSync: summary,
        lastError: null,
      };
      writeDaemonState(paths, state);

      if (summary.committed || summary.pushed || summary.pulled || summary.diverged) {
        appendDaemonLog(
          paths.daemonLogPath,
          summary.diverged ? "WARN" : "INFO",
          `tick(${trigger}): +${summary.turnsAdded} turns, committed=${summary.committed}${summary.commitSha ? `(${summary.commitSha.slice(0, 7)})` : ""}, pulled=${summary.pulled}, pushed=${summary.pushed}${summary.deviceBranchCreated ? `, forked=${summary.deviceBranchCreated}` : ""}`,
        );
      }
    } catch (err: unknown) {
      const errMsg = err instanceof Error ? err.message : String(err);
      state = {
        ...state,
        totalTicks: state.totalTicks + 1,
        lastTickAt: new Date().toISOString(),
        lastError: errMsg,
      };
      writeDaemonState(paths, state);
      appendDaemonLog(paths.daemonLogPath, "ERROR", `tick(${trigger}) failed: ${errMsg}`);
    } finally {
      ticking = false;
      if (queued && !stopping) {
        queued = false;
        void executeTick("queued");
      }
    }
  };

  // Attach fs.watch on detected harness directories for low-latency snapshots
  const { results: detections } = await registry.detectAll();
  for (const det of detections) {
    if (!det.detected || !det.dataDir || !existsSync(det.dataDir)) {
      continue;
    }
    try {
      const w = watch(det.dataDir, { recursive: true }, () => {
        if (stopping) return;
        if (debounceTimer) clearTimeout(debounceTimer);
        debounceTimer = setTimeout(() => {
          void executeTick(`fs:${det.harness}`);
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

  // Run initial tick immediately
  await executeTick("startup");

  // Periodic polling interval
  const pollTimer = setInterval(() => {
    void executeTick("poll");
  }, intervalMs);

  await new Promise<void>((resolvePromise) => {
    const shutdown = (signal: string) => {
      if (stopping) return;
      stopping = true;
      clearInterval(pollTimer);
      if (debounceTimer) clearTimeout(debounceTimer);
      for (const w of watchers) {
        try {
          w.close();
        } catch {
          // ignore
        }
      }
      state = {
        ...state,
        status: "stopped",
        pid: null,
        stoppedAt: new Date().toISOString(),
      };
      writeDaemonState(paths, state);
      clearDaemonPid(paths);
      appendDaemonLog(paths.daemonLogPath, "INFO", `sgit daemon stopped (${signal})`);
      resolvePromise();
    };

    process.once("SIGTERM", () => shutdown("SIGTERM"));
    process.once("SIGINT", () => shutdown("SIGINT"));
  });
}

export async function startDetachedDaemon(
  repo: SgitRepository,
  options: StartDetachedDaemonOptions,
): Promise<DaemonStatusReport> {
  repo.ensureInitialized();
  const current = getDaemonStatus(repo.paths);
  if (current.running) {
    return current;
  }

  const rawArg1 = options.entryScript ?? process.argv[1];
  const isCompiledBinary =
    !rawArg1 ||
    rawArg1.startsWith("/$bunfs/") ||
    rawArg1.startsWith("B:/~BUN/") ||
    !(rawArg1.endsWith(".ts") || rawArg1.endsWith(".js") || rawArg1.endsWith(".mjs"));

  const spawnCmd = isCompiledBinary ? [process.execPath] : [process.execPath, rawArg1];

  mkdirSync(dirname(repo.paths.daemonLogPath), { recursive: true });
  const logFd = openSync(repo.paths.daemonLogPath, "a");

  const args = [
    ...spawnCmd,
    "--home",
    options.sgitHome,
    ...(options.harnessHome ? ["--harness-home", options.harnessHome] : []),
    "daemon",
    "_run",
    "--interval-ms",
    String(options.intervalMs),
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
      SGIT_HOME: options.sgitHome,
      ...(options.harnessHome ? { SGIT_HARNESS_HOME: options.harnessHome } : {}),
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
