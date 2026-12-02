export interface DownloadProgressSnapshot {
  readonly receivedBytes: number;
  readonly totalBytes: number | null;
  readonly percent: number | null;
  readonly bytesPerSecond: number;
  readonly done: boolean;
}

export interface DownloadProgressReporterOptions {
  readonly isTTY: boolean;
  readonly silent?: boolean;
  readonly write: (chunk: string) => void;
  readonly now?: () => number;
  readonly minIntervalMs?: number;
  readonly speedWindowMs?: number;
  readonly onProgress?: (snapshot: DownloadProgressSnapshot) => void;
}

export interface DownloadProgressReporter {
  readonly update: (receivedBytes: number, totalBytes: number | null) => void;
  readonly reset: () => void;
  readonly finish: (success: boolean, finalBytes?: number, totalBytes?: number | null) => void;
}

const DEFAULT_SPEED_WINDOW_MS = 3_000;
const DEFAULT_TTY_MIN_INTERVAL_MS = 100; // ~10 Hz
const NON_TTY_MILESTONES = [25, 50, 75, 100] as const;
const MEGABYTE = 1024 * 1024;
const KILOBYTE = 1024;

interface SpeedSample {
  readonly atMs: number;
  readonly bytes: number;
}

/**
 * Rolling time-window transfer speed tracker (default 3 seconds).
 */
export class RollingSpeedTracker {
  private readonly windowMs: number;
  private samples: SpeedSample[] = [];

  constructor(windowMs: number = DEFAULT_SPEED_WINDOW_MS) {
    this.windowMs = Math.max(100, windowMs);
  }

  reset(initialBytes: number = 0, nowMs?: number): void {
    this.samples = nowMs !== undefined ? [{ atMs: nowMs, bytes: Math.max(0, initialBytes) }] : [];
  }

  record(receivedBytes: number, nowMs: number): number {
    const safeBytes = Math.max(0, receivedBytes);
    if (this.samples.length > 0 && safeBytes < this.samples[this.samples.length - 1]!.bytes) {
      // Download restarted (e.g. HTTP 416 full restart); reset rolling window
      this.samples = [{ atMs: nowMs, bytes: safeBytes }];
      return 0;
    }

    const last = this.samples[this.samples.length - 1];
    if (last && nowMs <= last.atMs) {
      this.samples[this.samples.length - 1] = { atMs: last.atMs, bytes: safeBytes };
    } else {
      this.samples.push({ atMs: nowMs, bytes: safeBytes });
    }

    const cutoff = nowMs - this.windowMs;
    while (this.samples.length > 2 && this.samples[1]!.atMs <= cutoff) {
      this.samples.shift();
    }

    if (this.samples.length < 2) {
      return 0;
    }

    const oldest = this.samples[0]!;
    const latest = this.samples[this.samples.length - 1]!;
    const elapsedMs = latest.atMs - oldest.atMs;
    if (elapsedMs < 50) {
      return 0;
    }

    const deltaBytes = Math.max(0, latest.bytes - oldest.bytes);
    return (deltaBytes * 1000) / elapsedMs;
  }
}

export function formatMegabytes(bytes: number): string {
  const safeBytes = Math.max(0, bytes);
  return (safeBytes / MEGABYTE).toFixed(1);
}

export function formatTransferRate(bytesPerSecond: number): string {
  const safe = Number.isFinite(bytesPerSecond) && bytesPerSecond > 0 ? bytesPerSecond : 0;
  if (safe >= MEGABYTE * 0.1 || safe === 0) {
    return `${(safe / MEGABYTE).toFixed(1)} MB/s`;
  }
  if (safe >= KILOBYTE) {
    return `${Math.round(safe / KILOBYTE)} KB/s`;
  }
  return `${Math.round(safe)} B/s`;
}

/**
 * Formats a concise single-line download progress string, e.g.:
 *   `  42%  18.3 / 43.6 MB · 5.2 MB/s`
 */
export function formatDownloadProgressLine(snapshot: DownloadProgressSnapshot): string {
  const speed = formatTransferRate(snapshot.bytesPerSecond);
  const receivedMb = formatMegabytes(snapshot.receivedBytes);

  if (snapshot.totalBytes !== null && snapshot.totalBytes > 0) {
    const pct = snapshot.done
      ? 100
      : Math.min(100, Math.max(0, snapshot.percent ?? Math.floor((snapshot.receivedBytes / snapshot.totalBytes) * 100)));
    const totalMb = formatMegabytes(snapshot.totalBytes);
    const pctLabel = `${String(pct).padStart(3, " ")}%`;
    return ` ${pctLabel}  ${receivedMb} / ${totalMb} MB · ${speed}`;
  }

  return `  ${receivedMb} MB · ${speed}`;
}

/**
 * Creates a download progress reporter that:
 * - Renders smooth single-line `\r` progress at ~10 Hz on TTY
 * - Emits clean 25% / 50% / 75% / 100% milestone lines when non-TTY
 * - Stays completely silent when `silent: true` (e.g. `--json` mode)
 */
export function createDownloadProgressReporter(
  options: DownloadProgressReporterOptions,
): DownloadProgressReporter {
  const now = options.now ?? (() => Date.now());
  const minIntervalMs = options.minIntervalMs ?? DEFAULT_TTY_MIN_INTERVAL_MS;
  const speedTracker = new RollingSpeedTracker(options.speedWindowMs ?? DEFAULT_SPEED_WINDOW_MS);

  let lastRenderAtMs = -Infinity;
  let lastLineLength = 0;
  let wroteTtyLine = false;
  let lastMilestoneIndex = -1;
  let lastReceivedBytes = 0;
  let lastTotalBytes: number | null = null;
  let finished = false;

  const renderTtyLine = (line: string, newline: boolean): void => {
    const padLen = Math.max(0, lastLineLength - line.length);
    const padded = padLen > 0 ? `${line}${" ".repeat(padLen)}` : line;
    options.write(`\r${padded}${newline ? "\n" : ""}`);
    lastLineLength = newline ? 0 : line.length;
    wroteTtyLine = !newline;
  };

  const emitSnapshot = (
    receivedBytes: number,
    totalBytes: number | null,
    done: boolean,
  ): void => {
    const nowMs = now();
    const safeReceived = Math.max(0, receivedBytes);
    const safeTotal = totalBytes !== null && Number.isFinite(totalBytes) && totalBytes > 0 ? totalBytes : null;
    const speed = speedTracker.record(safeReceived, nowMs);
    const percent =
      safeTotal !== null
        ? done
          ? 100
          : Math.min(100, Math.max(0, Math.floor((safeReceived / safeTotal) * 100)))
        : null;

    lastReceivedBytes = safeReceived;
    lastTotalBytes = safeTotal;

    const snapshot: DownloadProgressSnapshot = {
      receivedBytes: safeReceived,
      totalBytes: safeTotal,
      percent,
      bytesPerSecond: speed,
      done,
    };

    options.onProgress?.(snapshot);

    if (options.silent) {
      return;
    }

    if (options.isTTY) {
      if (done || nowMs - lastRenderAtMs >= minIntervalMs) {
        renderTtyLine(formatDownloadProgressLine(snapshot), done);
        lastRenderAtMs = nowMs;
      }
      return;
    }

    // Non-TTY: emit clean newline milestones at 25%, 50%, 75%, 100%
    if (percent !== null) {
      let nextIdx = lastMilestoneIndex;
      for (let i = lastMilestoneIndex + 1; i < NON_TTY_MILESTONES.length; i += 1) {
        if (percent >= NON_TTY_MILESTONES[i]!) {
          nextIdx = i;
        }
      }
      if (nextIdx > lastMilestoneIndex) {
        lastMilestoneIndex = nextIdx;
        const milestoneSnapshot: DownloadProgressSnapshot = {
          ...snapshot,
          percent: done ? 100 : NON_TTY_MILESTONES[nextIdx]!,
        };
        options.write(`${formatDownloadProgressLine(milestoneSnapshot)}\n`);
      }
    } else if (done) {
      options.write(`${formatDownloadProgressLine(snapshot)}\n`);
    }
  };

  return {
    update(receivedBytes: number, totalBytes: number | null): void {
      if (finished) {
        return;
      }
      emitSnapshot(receivedBytes, totalBytes, false);
    },

    reset(): void {
      speedTracker.reset(0, now());
      lastReceivedBytes = 0;
      lastMilestoneIndex = -1;
    },

    finish(success: boolean, finalBytes?: number, totalBytes?: number | null): void {
      if (finished) {
        return;
      }
      finished = true;
      if (success) {
        const bytes = finalBytes ?? lastReceivedBytes;
        const total = totalBytes !== undefined ? totalBytes : (lastTotalBytes ?? (bytes > 0 ? bytes : null));
        emitSnapshot(bytes, total, true);
      } else if (!options.silent && options.isTTY && wroteTtyLine) {
        options.write("\n");
        wroteTtyLine = false;
        lastLineLength = 0;
      }
    },
  };
}
