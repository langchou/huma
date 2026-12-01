import { existsSync, mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { dirname } from "node:path";
import { z } from "zod";
import type { HumaPaths } from "../utils/paths.ts";

export const DEFAULT_DAEMON_IDLE_SECONDS = 60;

export const DaemonPhaseSchema = z.enum([
  "idle",
  "watching",
  "snapshotting",
  "uploading",
  "paused",
  "error",
]);
export type DaemonPhase = z.infer<typeof DaemonPhaseSchema>;

export const DaemonSyncSummarySchema = z.object({
  at: z.string(),
  ingestedCreated: z.number().int().nonnegative(),
  ingestedUpdated: z.number().int().nonnegative(),
  turnsAdded: z.number().int().nonnegative(),
  artifactsWritten: z.number().int().nonnegative(),
  committed: z.boolean(),
  commitSha: z.string().nullable(),
  remoteName: z.string().nullable(),
  pushed: z.boolean(),
  pulled: z.boolean(),
  diverged: z.boolean(),
  deviceBranchCreated: z.string().optional(),
  error: z.string().optional(),
});
export type DaemonSyncSummary = z.infer<typeof DaemonSyncSummarySchema>;

export const DaemonStateSchema = z.object({
  status: z.enum(["running", "stopped"]),
  pid: z.number().int().positive().nullable(),
  startedAt: z.string().nullable(),
  stoppedAt: z.string().nullable(),
  intervalMs: z.number().nonnegative(),
  remoteName: z.string().nullable(),
  autoPush: z.boolean(),
  totalTicks: z.number().int().nonnegative(),
  totalCommits: z.number().int().nonnegative(),
  totalSyncs: z.number().int().nonnegative(),
  lastTickAt: z.string().nullable(),
  lastSync: DaemonSyncSummarySchema.nullable(),
  lastError: z.string().nullable(),
  // Extended telemetry fields (all defaulted for 100% backward compatibility)
  phase: DaemonPhaseSchema.default("idle"),
  paused: z.boolean().default(false),
  idleSeconds: z.number().nonnegative().default(DEFAULT_DAEMON_IDLE_SECONDS),
  pendingUpload: z.boolean().default(false),
  pendingUploadCommits: z.number().int().nonnegative().default(0),
  lastActivityAt: z.string().nullable().default(null),
  lastUploadAt: z.string().nullable().default(null),
  trackedSessionsCount: z.number().int().nonnegative().default(0),
  lastSyncNowNonce: z.string().nullable().default(null),
});
export type DaemonState = z.infer<typeof DaemonStateSchema>;
export type DaemonStateInput = z.input<typeof DaemonStateSchema>;

export const DaemonControlSchema = z.object({
  paused: z.boolean().default(false),
  syncNowRequestedAt: z.string().nullable().default(null),
  syncNowNonce: z.string().nullable().default(null),
  updatedAt: z.string().nullable().default(null),
});
export type DaemonControl = z.infer<typeof DaemonControlSchema>;
export type DaemonControlInput = z.input<typeof DaemonControlSchema>;

export interface DaemonStatusReport {
  running: boolean;
  stalePidCleaned: boolean;
  pid: number | null;
  state: DaemonState | null;
  logPath: string;
}

function writeJsonAtomically(filePath: string, payload: unknown): void {
  mkdirSync(dirname(filePath), { recursive: true });
  const tmpPath = `${filePath}.tmp.${process.pid}.${Date.now()}`;
  writeFileSync(tmpPath, `${JSON.stringify(payload, null, 2)}\n`, "utf-8");
  renameSync(tmpPath, filePath);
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

export function readPidFile(pidPath: string): number | null {
  if (!existsSync(pidPath)) {
    return null;
  }
  try {
    const text = readFileSync(pidPath, "utf-8").trim();
    const pid = Number.parseInt(text, 10);
    return Number.isInteger(pid) && pid > 0 ? pid : null;
  } catch {
    return null;
  }
}

export function writePidFile(pidPath: string, pid: number): void {
  mkdirSync(dirname(pidPath), { recursive: true });
  writeFileSync(pidPath, `${pid}\n`, "utf-8");
}

export function clearPidFile(pidPath: string): void {
  if (existsSync(pidPath)) {
    rmSync(pidPath, { force: true });
  }
}

export function readDaemonPid(paths: HumaPaths): number | null {
  return readPidFile(paths.daemonPidPath);
}

export function writeDaemonPid(paths: HumaPaths, pid: number): void {
  writePidFile(paths.daemonPidPath, pid);
}

export function clearDaemonPid(paths: HumaPaths): void {
  clearPidFile(paths.daemonPidPath);
}

export function readDaemonState(paths: HumaPaths): DaemonState | null {
  if (!existsSync(paths.daemonStatePath)) {
    return null;
  }
  try {
    const raw = JSON.parse(readFileSync(paths.daemonStatePath, "utf-8"));
    const parsed = DaemonStateSchema.safeParse(raw);
    return parsed.success ? parsed.data : null;
  } catch {
    return null;
  }
}

export function writeDaemonState(paths: HumaPaths, state: DaemonStateInput): DaemonState {
  const parsed = DaemonStateSchema.parse(state);
  writeJsonAtomically(paths.daemonStatePath, parsed);
  return parsed;
}

export function readDaemonControl(paths: HumaPaths): DaemonControl {
  if (!existsSync(paths.daemonControlPath)) {
    return DaemonControlSchema.parse({});
  }
  try {
    const raw = JSON.parse(readFileSync(paths.daemonControlPath, "utf-8"));
    const parsed = DaemonControlSchema.safeParse(raw);
    return parsed.success ? parsed.data : DaemonControlSchema.parse({});
  } catch {
    return DaemonControlSchema.parse({});
  }
}

export function writeDaemonControl(paths: HumaPaths, control: DaemonControlInput): DaemonControl {
  const parsed = DaemonControlSchema.parse({
    ...control,
    updatedAt: control.updatedAt ?? new Date().toISOString(),
  });
  writeJsonAtomically(paths.daemonControlPath, parsed);
  return parsed;
}

export function updateDaemonControl(
  paths: HumaPaths,
  patch: Partial<DaemonControlInput>,
): DaemonControl {
  const current = readDaemonControl(paths);
  return writeDaemonControl(paths, {
    ...current,
    ...patch,
    updatedAt: new Date().toISOString(),
  });
}

export function getDaemonStatus(paths: HumaPaths): DaemonStatusReport {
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
        phase: state.paused ? "paused" : "idle",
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
  paths: HumaPaths,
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
          phase: state.paused ? "paused" : "idle",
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
      phase: state.paused ? "paused" : "idle",
      stoppedAt: new Date().toISOString(),
    });
  }
  return { stopped: true, wasRunning: true, pid: targetPid };
}
