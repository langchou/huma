import { existsSync, mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { dirname } from "node:path";
import type { SgitPaths } from "../utils/paths.ts";

export interface DaemonSyncSummary {
  at: string;
  ingestedCreated: number;
  ingestedUpdated: number;
  turnsAdded: number;
  artifactsWritten: number;
  committed: boolean;
  commitSha: string | null;
  remoteName: string | null;
  pushed: boolean;
  pulled: boolean;
  diverged: boolean;
  deviceBranchCreated?: string;
  error?: string;
}

export interface DaemonState {
  status: "running" | "stopped";
  pid: number | null;
  startedAt: string | null;
  stoppedAt: string | null;
  intervalMs: number;
  remoteName: string | null;
  autoPush: boolean;
  totalTicks: number;
  totalCommits: number;
  totalSyncs: number;
  lastTickAt: string | null;
  lastSync: DaemonSyncSummary | null;
  lastError: string | null;
}

export interface DaemonStatusReport {
  running: boolean;
  stalePidCleaned: boolean;
  pid: number | null;
  state: DaemonState | null;
  logPath: string;
}

export function isProcessAlive(pid: number): boolean {
  if (!Number.isInteger(pid) || pid <= 0) {
    return false;
  }
  try {
    process.kill(pid, 0);
    return true;
  } catch (err: unknown) {
    const code = (err as NodeJS.ErrnoException)?.code;
    // EPERM means the process exists but belongs to another user
    return code === "EPERM";
  }
}

export function readDaemonPid(paths: SgitPaths): number | null {
  if (!existsSync(paths.daemonPidPath)) {
    return null;
  }
  try {
    const text = readFileSync(paths.daemonPidPath, "utf-8").trim();
    const pid = Number.parseInt(text, 10);
    return Number.isInteger(pid) && pid > 0 ? pid : null;
  } catch {
    return null;
  }
}

export function writeDaemonPid(paths: SgitPaths, pid: number): void {
  mkdirSync(dirname(paths.daemonPidPath), { recursive: true });
  writeFileSync(paths.daemonPidPath, `${pid}\n`, "utf-8");
}

export function clearDaemonPid(paths: SgitPaths): void {
  if (existsSync(paths.daemonPidPath)) {
    rmSync(paths.daemonPidPath, { force: true });
  }
}

export function readDaemonState(paths: SgitPaths): DaemonState | null {
  if (!existsSync(paths.daemonStatePath)) {
    return null;
  }
  try {
    return JSON.parse(readFileSync(paths.daemonStatePath, "utf-8")) as DaemonState;
  } catch {
    return null;
  }
}

export function writeDaemonState(paths: SgitPaths, state: DaemonState): void {
  mkdirSync(dirname(paths.daemonStatePath), { recursive: true });
  const tmpPath = `${paths.daemonStatePath}.tmp.${process.pid}`;
  writeFileSync(tmpPath, `${JSON.stringify(state, null, 2)}\n`, "utf-8");
  renameSync(tmpPath, paths.daemonStatePath);
}

export function getDaemonStatus(paths: SgitPaths): DaemonStatusReport {
  const pid = readDaemonPid(paths);
  const state = readDaemonState(paths);
  let stalePidCleaned = false;

  if (pid !== null && isProcessAlive(pid)) {
    return {
      running: true,
      stalePidCleaned: false,
      pid,
      state,
      logPath: paths.daemonLogPath,
    };
  }

  if (pid !== null) {
    clearDaemonPid(paths);
    stalePidCleaned = true;
    if (state && state.status === "running") {
      writeDaemonState(paths, {
        ...state,
        status: "stopped",
        pid: null,
        stoppedAt: new Date().toISOString(),
      });
    }
  }

  return {
    running: false,
    stalePidCleaned,
    pid: null,
    state: readDaemonState(paths),
    logPath: paths.daemonLogPath,
  };
}

export async function stopDaemonProcess(
  paths: SgitPaths,
  timeoutMs = 5000,
): Promise<{ stopped: boolean; wasRunning: boolean; pid: number | null }> {
  const status = getDaemonStatus(paths);
  if (!status.running || status.pid === null) {
    return { stopped: true, wasRunning: false, pid: null };
  }

  const targetPid = status.pid;
  try {
    process.kill(targetPid, "SIGTERM");
  } catch {
    clearDaemonPid(paths);
    return { stopped: true, wasRunning: false, pid: targetPid };
  }

  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (!isProcessAlive(targetPid)) {
      clearDaemonPid(paths);
      const state = readDaemonState(paths);
      if (state && state.status === "running") {
        writeDaemonState(paths, {
          ...state,
          status: "stopped",
          pid: null,
          stoppedAt: new Date().toISOString(),
        });
      }
      return { stopped: true, wasRunning: true, pid: targetPid };
    }
    await Bun.sleep(50);
  }

  // Force kill if unresponsive after timeout
  try {
    process.kill(targetPid, "SIGKILL");
  } catch {
    // ignore
  }
  clearDaemonPid(paths);
  const state = readDaemonState(paths);
  if (state) {
    writeDaemonState(paths, {
      ...state,
      status: "stopped",
      pid: null,
      stoppedAt: new Date().toISOString(),
    });
  }
  return { stopped: true, wasRunning: true, pid: targetPid };
}
