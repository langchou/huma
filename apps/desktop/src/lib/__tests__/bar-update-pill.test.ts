import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { getTranslations, TRANSLATIONS } from "../i18n.ts";
import { __resetDemoStateForTests, subscribeEvent } from "../ipc.ts";
import { openMainWindow } from "../tauri.ts";
import type { DesktopUpdateState, NavNavigateEvent } from "../types.ts";
import {
  computeUpdateProgressPercent,
  formatPopoverUpdatePill,
  formatTitleBarUpdatePill,
  shouldShowUpdatePill,
} from "../update-helpers.ts";

const NOW_MS = Date.parse("2026-12-05T12:00:00.000Z");
const FUTURE_SNOOZE = "2026-12-08T12:00:00.000Z";
const PAST_SNOOZE = "2026-12-04T12:00:00.000Z";

function makeUpdateState(overrides: Partial<DesktopUpdateState> = {}): DesktopUpdateState {
  return {
    phase: "available",
    currentVersion: "2.3.1",
    latestVersion: "2.3.2",
    tagName: "v2.3.2",
    canSelfUpdate: true,
    snoozedUntil: null,
    skippedVersion: null,
    ...overrides,
  };
}

describe("Popover & TitleBar update pill formatting", () => {
  const trZh = getTranslations("zh-CN");
  const trEn = getTranslations("en");

  test("returns null for null, idle, checking, and upToDate states", () => {
    expect(formatPopoverUpdatePill(null, trZh, NOW_MS)).toBeNull();
    expect(formatTitleBarUpdatePill(null, trZh, NOW_MS)).toBeNull();
    for (const phase of ["idle", "checking", "upToDate"] as const) {
      const st = makeUpdateState({ phase });
      expect(shouldShowUpdatePill(st, { nowMs: NOW_MS })).toBe(false);
      expect(formatPopoverUpdatePill(st, trZh, NOW_MS)).toBeNull();
      expect(formatPopoverUpdatePill(st, trEn, NOW_MS)).toBeNull();
      expect(formatTitleBarUpdatePill(st, trZh, NOW_MS)).toBeNull();
    }
  });

  test("formats available and manual updates with normalized version tags in zh-CN & en", () => {
    const autoState = makeUpdateState({ latestVersion: "v2.3.2", canSelfUpdate: true });
    const zhAuto = formatPopoverUpdatePill(autoState, trZh, NOW_MS)!;
    const enAuto = formatPopoverUpdatePill(autoState, trEn, NOW_MS)!;
    expect(zhAuto.label).toBe("去更新 v2.3.2");
    expect(enAuto.label).toBe("Update v2.3.2");
    expect(zhAuto.tone).toBe("available");
    expect(zhAuto.isError).toBe(false);
    expect(zhAuto.tooltip).toContain("v2.3.2");
    expect(enAuto.tooltip).toContain("v2.3.2");

    const manualState = makeUpdateState({ latestVersion: "2.3.2", canSelfUpdate: false });
    const zhManual = formatPopoverUpdatePill(manualState, trZh, NOW_MS)!;
    const enManual = formatPopoverUpdatePill(manualState, trEn, NOW_MS)!;
    expect(zhManual.label).toBe("去更新 v2.3.2");
    expect(enManual.label).toBe("Update v2.3.2");
    expect(zhManual.tooltip).toContain("手动");
    expect(enManual.tooltip).toContain("manual");

    const noVer = makeUpdateState({ latestVersion: undefined, tagName: undefined });
    expect(formatPopoverUpdatePill(noVer, trZh, NOW_MS)?.label).toBe("去更新");
    expect(formatPopoverUpdatePill(noVer, trEn, NOW_MS)?.label).toBe("Update");
  });

  test("formats downloading, reconnecting, verifying, and unpacking phases with indeterminate fallback", () => {
    const dl = makeUpdateState({
      phase: "downloading",
      bytesDownloaded: 45,
      totalBytes: 100,
    });
    expect(computeUpdateProgressPercent(dl)).toBe(45);
    expect(formatPopoverUpdatePill(dl, trZh, NOW_MS)?.label).toBe("更新中 45%");
    expect(formatPopoverUpdatePill(dl, trEn, NOW_MS)?.label).toBe("Updating 45%");
    expect(formatPopoverUpdatePill(dl, trZh, NOW_MS)?.tone).toBe("progress");

    const reconnecting = makeUpdateState({
      phase: "reconnecting",
      bytesDownloaded: 30,
      totalBytes: 0,
    });
    expect(computeUpdateProgressPercent(reconnecting)).toBeNull();
    expect(formatPopoverUpdatePill(reconnecting, trZh, NOW_MS)?.label).toBe("更新中…");
    expect(formatPopoverUpdatePill(reconnecting, trEn, NOW_MS)?.label).toBe("Updating…");

    for (const phase of ["verifying", "unpacking"] as const) {
      const st = makeUpdateState({ phase, bytesDownloaded: 100, totalBytes: 100 });
      expect(formatPopoverUpdatePill(st, trZh, NOW_MS)?.label).toBe("更新中…");
      expect(formatPopoverUpdatePill(st, trEn, NOW_MS)?.label).toBe("Updating…");
      expect(formatTitleBarUpdatePill(st, trZh, NOW_MS)?.label).toBe(trZh.top.updateVerifying);
    }
  });

  test("formats readyToRestart and error phases cleanly", () => {
    const ready = makeUpdateState({ phase: "readyToRestart", latestVersion: "2.3.2" });
    const zhReady = formatPopoverUpdatePill(ready, trZh, NOW_MS)!;
    const enReady = formatPopoverUpdatePill(ready, trEn, NOW_MS)!;
    expect(zhReady.label).toBe("重启更新");
    expect(enReady.label).toBe("Restart");
    expect(zhReady.tone).toBe("ready");
    expect(zhReady.tooltip).toContain("v2.3.2");

    const err = makeUpdateState({ phase: "error", error: "checksum mismatch" });
    const zhErr = formatPopoverUpdatePill(err, trZh, NOW_MS)!;
    const enErr = formatPopoverUpdatePill(err, trEn, NOW_MS)!;
    expect(zhErr.label).toBe("重试更新");
    expect(enErr.label).toBe("Retry");
    expect(zhErr.tone).toBe("error");
    expect(zhErr.isError).toBe(true);
    expect(zhErr.tooltip).toContain("checksum mismatch");
    expect(enErr.tooltip).toContain("checksum mismatch");
  });

  test("respects snooze/skip on available, but always shows ready/downloading/error in popover", () => {
    // Snoozed available -> hidden in both popover and titlebar
    const snoozedAvail = makeUpdateState({ phase: "available", snoozedUntil: FUTURE_SNOOZE });
    expect(formatPopoverUpdatePill(snoozedAvail, trZh, NOW_MS)).toBeNull();
    expect(formatTitleBarUpdatePill(snoozedAvail, trZh, NOW_MS)).toBeNull();

    // Expired snooze -> visible again
    const expiredSnooze = makeUpdateState({ phase: "available", snoozedUntil: PAST_SNOOZE });
    expect(formatPopoverUpdatePill(expiredSnooze, trZh, NOW_MS)?.label).toBe("去更新 v2.3.2");

    // Skipped version matches ignoring leading 'v' -> hidden
    const skippedAvail = makeUpdateState({
      phase: "available",
      latestVersion: "2.3.2",
      skippedVersion: "v2.3.2",
    });
    expect(formatPopoverUpdatePill(skippedAvail, trZh, NOW_MS)).toBeNull();

    // Newer version than skipped -> visible
    const newerAvail = makeUpdateState({
      phase: "available",
      latestVersion: "2.3.3",
      skippedVersion: "2.3.2",
    });
    expect(formatPopoverUpdatePill(newerAvail, trZh, NOW_MS)?.label).toBe("去更新 v2.3.3");

    // Ready / downloading / error ALWAYS show in popover even if snoozed/skipped
    const snoozedReady = makeUpdateState({
      phase: "readyToRestart",
      snoozedUntil: FUTURE_SNOOZE,
      skippedVersion: "2.3.2",
    });
    expect(formatPopoverUpdatePill(snoozedReady, trZh, NOW_MS)?.label).toBe("重启更新");
    expect(formatTitleBarUpdatePill(snoozedReady, trZh, NOW_MS)).toBeNull();

    const snoozedDl = makeUpdateState({
      phase: "downloading",
      bytesDownloaded: 20,
      totalBytes: 100,
      snoozedUntil: FUTURE_SNOOZE,
    });
    expect(formatPopoverUpdatePill(snoozedDl, trZh, NOW_MS)?.label).toBe("更新中 20%");

    const snoozedErr = makeUpdateState({ phase: "error", snoozedUntil: FUTURE_SNOOZE });
    expect(formatPopoverUpdatePill(snoozedErr, trZh, NOW_MS)?.label).toBe("重试更新");
  });
});

describe("openMainWindow openUpdateModal plumbing & i18n parity", () => {
  beforeEach(() => {
    __resetDemoStateForTests();
  });

  afterEach(() => {
    __resetDemoStateForTests();
  });

  test("supports both options object and legacy positional openUpdateModal arguments", async () => {
    const navEvents: NavNavigateEvent[] = [];
    const humaEvents: NavNavigateEvent[] = [];
    const u1 = await subscribeEvent("nav:navigate", (p) => navEvents.push(p));
    const u2 = await subscribeEvent("huma:navigate", (p) => humaEvents.push(p));

    try {
      await openMainWindow("settings", undefined, { openUpdateModal: true });
      await openMainWindow("settings", undefined, "updates", true);
      await openMainWindow("sessions", "claude-code");

      expect(navEvents).toEqual([
        { view: "settings", tab: "updates", openUpdateModal: true },
        { view: "settings", tab: "updates", openUpdateModal: true },
        { view: "sessions", harness: "claude-code" },
      ]);
      expect(humaEvents).toEqual(navEvents);
    } finally {
      u1();
      u2();
    }
  });

  test("preserves 100% en <-> zh-CN key parity for popover updatePill strings", () => {
    const zhKeys = Object.keys(TRANSLATIONS["zh-CN"].popover).sort();
    const enKeys = Object.keys(TRANSLATIONS.en.popover).sort();
    expect(zhKeys).toEqual(enKeys);
    for (const key of [
      "updatePillAvailable",
      "updatePillAvailableTip",
      "updatePillManualTip",
      "updatePillUpdating",
      "updatePillUpdatingTip",
      "updatePillReady",
      "updatePillReadyTip",
      "updatePillRetry",
      "updatePillRetryTip",
    ]) {
      expect(typeof (TRANSLATIONS["zh-CN"].popover as Record<string, unknown>)[key]).toBe(
        typeof (TRANSLATIONS.en.popover as Record<string, unknown>)[key],
      );
    }
  });

  test("renders .pop-update-pill in both normal and needsSetup footers with descender-safe Liquid Glass CSS", () => {
    const popoverTsx = readFileSync(
      resolve(import.meta.dir, "../../popover/TrayPopoverApp.tsx"),
      "utf8",
    );
    const popoverCss = readFileSync(resolve(import.meta.dir, "../../styles/popover.css"), "utf8");

    expect(popoverTsx.split("{updatePillNode}").length - 1).toBe(2);
    expect(popoverTsx).toContain(
      'openMainWindow("settings", undefined, { tab: "updates", openUpdateModal: true })',
    );
    expect(popoverCss).toContain(".pop-update-pill {");
    expect(popoverCss).toContain("line-height: 1.35;");
    expect(popoverCss).toContain("flex-shrink: 0;");
    expect(popoverCss).toContain(".pop-update-pill.is-error {");
    expect(popoverCss).toContain(".pop-update-dot {");
  });
});
