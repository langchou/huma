import { normalizeVersion } from "./changelog-merge.ts";
import { formatSpeed, type TranslationBundle } from "./i18n.ts";
import type { DesktopUpdateState } from "./types.ts";

export interface TitleBarUpdatePillInfo {
  label: string;
  canSnooze: boolean;
  isError: boolean;
}

export type PopoverUpdatePillTone = "available" | "progress" | "ready" | "error";

export interface PopoverUpdatePillInfo {
  label: string;
  tooltip: string;
  tone: PopoverUpdatePillTone;
  version: string;
  isError: boolean;
}

export function isUpdateSnoozed(snoozedUntil?: string | null, nowMs = Date.now()): boolean {
  if (!snoozedUntil) return false;
  const ts = Date.parse(snoozedUntil);
  return !Number.isNaN(ts) && ts > nowMs;
}

export function isUpdateVersionSkipped(
  skippedVersion?: string | null,
  latestVersion?: string | null,
): boolean {
  if (!skippedVersion || !latestVersion) return false;
  return normalizeVersion(skippedVersion) === normalizeVersion(latestVersion);
}

/**
 * Determines whether an update pill should be shown for the given `DesktopUpdateState`.
 * - Suppresses `idle`, `upToDate`, and `checking`.
 * - Always shows active progress (`downloading`, `reconnecting`, `verifying`, `unpacking`) and `error`.
 * - Suppresses `available` when snoozed or skipped.
 * - `readyToRestart` is always shown by default (e.g. menubar popover), unless
 *   `respectSnoozeOnReady` is set (matching `TitleBar`'s inline hover-snooze button).
 */
export function shouldShowUpdatePill(
  updateState: DesktopUpdateState | null,
  options?: { nowMs?: number; respectSnoozeOnReady?: boolean },
): boolean {
  if (!updateState) return false;
  const { phase, snoozedUntil, skippedVersion, latestVersion } = updateState;
  if (phase === "idle" || phase === "upToDate" || phase === "checking") return false;
  const checkSuppression =
    phase === "available" ||
    (Boolean(options?.respectSnoozeOnReady) && phase === "readyToRestart");
  if (checkSuppression) {
    if (isUpdateSnoozed(snoozedUntil, options?.nowMs)) return false;
    if (isUpdateVersionSkipped(skippedVersion, latestVersion)) return false;
  }
  return true;
}

export function computeUpdateProgressPercent(updateState: DesktopUpdateState): number | null {
  const { bytesDownloaded, totalBytes } = updateState;
  if (
    typeof totalBytes !== "number" ||
    !Number.isFinite(totalBytes) ||
    totalBytes <= 0 ||
    typeof bytesDownloaded !== "number" ||
    !Number.isFinite(bytesDownloaded)
  ) {
    return null;
  }
  return Math.min(100, Math.max(0, Math.round((bytesDownloaded / totalBytes) * 100)));
}

export function formatTitleBarUpdatePill(
  updateState: DesktopUpdateState | null,
  tr: TranslationBundle,
  nowMs = Date.now(),
): TitleBarUpdatePillInfo | null {
  if (!shouldShowUpdatePill(updateState, { nowMs, respectSnoozeOnReady: true }) || !updateState) {
    return null;
  }
  const { phase, bytesPerSecond } = updateState;
  if (phase === "downloading" || phase === "reconnecting") {
    const pct = computeUpdateProgressPercent(updateState) ?? 0;
    const spd = bytesPerSecond ? ` · ${formatSpeed(bytesPerSecond)}` : "";
    return {
      label: `${tr.top.updateDownloading} ${pct}%${spd}`,
      canSnooze: false,
      isError: false,
    };
  }
  if (phase === "verifying" || phase === "unpacking") {
    return { label: tr.top.updateVerifying, canSnooze: false, isError: false };
  }
  if (phase === "readyToRestart") {
    return { label: tr.top.updateReady, canSnooze: true, isError: false };
  }
  if (phase === "error") {
    return { label: tr.top.updateFailed, canSnooze: true, isError: true };
  }
  return { label: tr.top.updateAvailable, canSnooze: true, isError: false };
}

export function formatPopoverUpdatePill(
  updateState: DesktopUpdateState | null,
  tr: TranslationBundle,
  nowMs = Date.now(),
): PopoverUpdatePillInfo | null {
  if (!shouldShowUpdatePill(updateState, { nowMs, respectSnoozeOnReady: false }) || !updateState) {
    return null;
  }
  const version = normalizeVersion(updateState.latestVersion ?? updateState.tagName ?? "");
  const { phase } = updateState;

  if (phase === "downloading" || phase === "reconnecting") {
    const pct = computeUpdateProgressPercent(updateState);
    return {
      label: tr.popover.updatePillUpdating(pct),
      tooltip: tr.popover.updatePillUpdatingTip,
      tone: "progress",
      version,
      isError: false,
    };
  }
  if (phase === "verifying" || phase === "unpacking") {
    return {
      label: tr.popover.updatePillUpdating(null),
      tooltip: tr.popover.updatePillUpdatingTip,
      tone: "progress",
      version,
      isError: false,
    };
  }
  if (phase === "readyToRestart") {
    return {
      label: tr.popover.updatePillReady,
      tooltip: tr.popover.updatePillReadyTip(version),
      tone: "ready",
      version,
      isError: false,
    };
  }
  if (phase === "error") {
    const errDetail = updateState.error?.trim();
    return {
      label: tr.popover.updatePillRetry,
      tooltip: errDetail
        ? `${tr.popover.updatePillRetryTip} (${errDetail})`
        : tr.popover.updatePillRetryTip,
      tone: "error",
      version,
      isError: true,
    };
  }
  return {
    label: tr.popover.updatePillAvailable(version),
    tooltip: updateState.canSelfUpdate
      ? tr.popover.updatePillAvailableTip(version)
      : tr.popover.updatePillManualTip(version),
    tone: "available",
    version,
    isError: false,
  };
}
