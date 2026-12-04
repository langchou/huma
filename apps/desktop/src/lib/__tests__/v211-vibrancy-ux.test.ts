import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { getTranslations, TRANSLATIONS } from "../i18n.ts";
import {
  __resetDemoStateForTests,
  humaApi,
  subscribeEvent,
  type QuotaInvalidatedEvent,
} from "../ipc.ts";
import {
  buildHumanQuotaBreakdownItems,
  computeHonestSyncCoverage,
} from "../quota-helpers.ts";

describe("v2.1.1 Pillar 1 — Native macOS translucent glass popover & zero ear smudge", () => {
  test("popover.css uses calibrated translucent smoked/frosted glass tokens and no ear drop-shadow filter", () => {
    const popoverCss = readFileSync(resolve(import.meta.dir, "../../styles/popover.css"), "utf-8");
    const shellTsx = readFileSync(resolve(import.meta.dir, "../../popover/ConcaveShell.tsx"), "utf-8");
    const popoverAppTsx = readFileSync(
      resolve(import.meta.dir, "../../popover/TrayPopoverApp.tsx"),
      "utf-8",
    );

    // Translucent dark & light shell stops for layering over live NSVisualEffectView
    expect(popoverCss).toContain("--pop-shell-top: rgba(14, 16, 24, 0.44);");
    expect(popoverCss).toContain("--pop-shell-mid: rgba(12, 14, 22, 0.54);");
    expect(popoverCss).toContain("--pop-shell-bottom: rgba(14, 16, 24, 0.6);");
    expect(popoverCss).toContain("--pop-shell-ambient: rgba(255, 255, 255, 0.025);");
    expect(popoverCss).toContain("--pop-shell-top: rgba(250, 251, 255, 0.42);");
    expect(popoverCss).toContain("--pop-shell-mid: rgba(246, 248, 252, 0.52);");
    expect(popoverCss).toContain("--pop-shell-bottom: rgba(242, 245, 250, 0.58);");

    // No outer CSS drop-shadow smudging the concave top ears
    const svgRule = /\.pop-shell-svg\s*\{([^}]+)\}/.exec(popoverCss)?.[1] ?? "";
    expect(svgRule).not.toContain("drop-shadow");
    expect(svgRule).not.toContain("filter:");

    // Masked downward-only shadow clips strictly below the top ears and punches out the glass interior
    expect(shellTsx).toContain("const shadowClipTop = geom.shoulder + 2;");
    expect(shellTsx).toContain('<path d={geom.fillPath} fill="black" />');

    // TrayPopoverApp syncs native macOS window appearance when theme changes
    expect(popoverAppTsx).toContain("humaApi.setPopoverAppearance(theme)");
  });

  test("setPopoverAppearance IPC helper resolves cleanly across dark, light, and system themes", async () => {
    __resetDemoStateForTests();
    await expect(humaApi.setPopoverAppearance("dark")).resolves.toBeUndefined();
    await expect(humaApi.setPopoverAppearance("light")).resolves.toBeUndefined();
    await expect(humaApi.setPopoverAppearance("system")).resolves.toBeUndefined();
  });
});

describe("v2.1.1 Pillar 3A — Honest cloud sync coverage (never 100% while cloud uploads pending)", () => {
  test("deducts pendingUploadSessions from all-scope cloud coverage and never shows 100%", () => {
    const res = computeHonestSyncCoverage({
      scopedTotal: 600,
      scopedLocallySynced: 600,
      isAllScope: true,
      hasCloudRemote: true,
      pendingUploadCommits: 6279,
      pendingUploadSessions: 580,
    });

    expect(res.syncedCount).toBe(20);
    expect(res.totalCount).toBe(600);
    expect(res.cloudPendingSessions).toBe(580);
    expect(res.hasCloudPending).toBe(true);
    expect(res.hasPendingWork).toBe(true);
    expect(res.percent).toBe(3);
  });

  test("caps coverage at 99% when only 1 session or pendingUploadCommits > 0 remain", () => {
    const oneSessionLeft = computeHonestSyncCoverage({
      scopedTotal: 600,
      scopedLocallySynced: 600,
      isAllScope: true,
      hasCloudRemote: true,
      pendingUploadCommits: 3,
      pendingUploadSessions: 1,
    });
    expect(oneSessionLeft.syncedCount).toBe(599);
    expect(oneSessionLeft.percent).toBe(99);
    expect(oneSessionLeft.hasCloudPending).toBe(true);

    const commitsOnly = computeHonestSyncCoverage({
      scopedTotal: 600,
      scopedLocallySynced: 600,
      isAllScope: true,
      hasCloudRemote: true,
      pendingUploadCommits: 6279,
      pendingUploadSessions: undefined,
    });
    expect(commitsOnly.syncedCount).toBe(599);
    expect(commitsOnly.cloudPendingSessions).toBe(1);
    expect(commitsOnly.percent).toBe(99);
    expect(commitsOnly.hasCloudPending).toBe(true);
  });

  test("scoped single-agent view never falsely claims 100% while cloud outbox has pending uploads", () => {
    const scoped = computeHonestSyncCoverage({
      scopedTotal: 120,
      scopedLocallySynced: 120,
      isAllScope: false,
      hasCloudRemote: true,
      pendingUploadCommits: 420,
      pendingUploadSessions: 18,
    });
    expect(scoped.percent).toBe(99);
    expect(scoped.hasCloudPending).toBe(true);
    expect(scoped.hasPendingWork).toBe(true);
  });

  test("reaches 100% once all cloud uploads complete or in local-only mode", () => {
    const cloudDone = computeHonestSyncCoverage({
      scopedTotal: 600,
      scopedLocallySynced: 600,
      isAllScope: true,
      hasCloudRemote: true,
      pendingUploadCommits: 0,
      pendingUploadSessions: 0,
    });
    expect(cloudDone.syncedCount).toBe(600);
    expect(cloudDone.percent).toBe(100);
    expect(cloudDone.hasPendingWork).toBe(false);

    const localOnly = computeHonestSyncCoverage({
      scopedTotal: 42,
      scopedLocallySynced: 42,
      isAllScope: true,
      hasCloudRemote: false,
      pendingUploadCommits: 99,
      pendingUploadSessions: 12,
    });
    expect(localOnly.syncedCount).toBe(42);
    expect(localOnly.percent).toBe(100);
    expect(localOnly.hasCloudPending).toBe(false);
    expect(localOnly.hasPendingWork).toBe(false);
  });
});

describe("v2.1.1 Pillar 3B — Plain-language Remotes storage UI & quota invalidation", () => {
  beforeEach(() => {
    __resetDemoStateForTests();
  });

  afterEach(() => {
    __resetDemoStateForTests();
  });

  test("RemotesView removes developer-jargon Compact/GC/WAL controls and uses simple one-click optimization", () => {
    const remotesTsx = readFileSync(
      resolve(import.meta.dir, "../../views/RemotesView.tsx"),
      "utf-8",
    );
    const overviewTsx = readFileSync(
      resolve(import.meta.dir, "../../views/OverviewView.tsx"),
      "utf-8",
    );
    const popoverTsx = readFileSync(
      resolve(import.meta.dir, "../../popover/TrayPopoverApp.tsx"),
      "utf-8",
    );

    const trZh = getTranslations("zh-CN");
    const trEn = getTranslations("en");

    expect(trZh.maintenance.toggleBtn).toBe("容量设置");
    expect(trEn.maintenance.toggleBtn).toBe("Storage Quota");
    expect(trZh.maintenance.optimizeHeading).toBe("云端空间优化");
    expect(trEn.maintenance.optimizeHeading).toBe("Cloud Storage Optimization");
    expect(trZh.maintenance.optimizeBtn).toBe("一键整理空间");
    expect(trEn.maintenance.optimizeBtn).toBe("Optimize Now");

    // Zero developer-jargon maintenance controls in RemotesView
    expect(remotesTsx).not.toContain("compactDryRunBtn");
    expect(remotesTsx).not.toContain("gcDryRunBtn");
    expect(remotesTsx).not.toContain("gcGraceDaysLabel");
    expect(remotesTsx).not.toContain("gcPruneWals");
    expect(remotesTsx).not.toContain("gcPruneChunks");
    expect(remotesTsx).not.toContain("appendOnlyNotice");
    expect(remotesTsx).not.toContain("dryRunRequiredHint");
    expect(remotesTsx).not.toContain("tr.maintenance.walsLabel");
    expect(remotesTsx).not.toContain("tr.maintenance.epochsLabel");

    // Simple one-click optimization + quota:invalidated live refresh wired in all 3 views
    expect(remotesTsx).toContain("tr.maintenance.optimizeHeading");
    expect(remotesTsx).toContain("tr.maintenance.optimizeBtn");
    expect(remotesTsx).toContain('subscribeEvent("quota:invalidated"');
    expect(overviewTsx).toContain('subscribeEvent("quota:invalidated"');
    expect(popoverTsx).toContain('subscribeEvent("quota:invalidated"');
  });

  test("buildHumanQuotaBreakdownItems hides zero-byte and WAL/Epoch plumbing while showing human items", () => {
    const trZh = getTranslations("zh-CN");
    const trEn = getTranslations("en");

    const packfilesAndLegacy = buildHumanQuotaBreakdownItems(
      {
        packfileCount: 4,
        packfilesBytes: 38_200_000,
        packsBytes: 3_100_000,
        chunksBytes: 1_600_000,
        bundlesBytes: 0,
        blobsBytes: 0,
      },
      "Google Drive 已用 0.0% (总容量 32.99 TB)",
      trZh,
    );
    expect(packfilesAndLegacy).toEqual([
      { key: "packfiles", label: "归档包", value: "4 个", mutedDetail: "(38.2 MB)" },
      { key: "session-data", label: "会话数据", value: "4.7 MB" },
      { key: "provider-context", mutedDetail: "Google Drive 已用 0.0% (总容量 32.99 TB)" },
    ]);

    // When packfiles=0 and packs/chunks=0, only provider context appears (no "0 B" clutter)
    const emptyV2 = buildHumanQuotaBreakdownItems(
      {
        packfileCount: 0,
        packfilesBytes: 0,
        packsBytes: 0,
        chunksBytes: 0,
        bundlesBytes: 0,
        blobsBytes: 0,
      },
      "Google Drive 0.0% of 32.99 TB",
      trEn,
    );
    expect(emptyV2).toEqual([
      { key: "provider-context", mutedDetail: "Google Drive 0.0% of 32.99 TB" },
    ]);
  });

  test("demo IPC emits quota:invalidated after daemonSyncNow, compactRemote, and gcRemote", async () => {
    const received: Array<QuotaInvalidatedEvent | null | undefined> = [];
    const unlisten = await subscribeEvent("quota:invalidated", (payload) => {
      received.push(payload);
    });

    try {
      await humaApi.daemonSyncNow();
      expect(received.length).toBe(1);
      expect(received[0]?.remoteName).toBeTruthy();

      await humaApi.compactRemote({ remoteName: "origin", dryRun: false });
      await humaApi.gcRemote({
        remoteName: "origin",
        dryRun: false,
        graceDays: 7,
        pruneOldWals: true,
        pruneOrphanChunks: true,
      });
      expect(received.length).toBeGreaterThanOrEqual(2);
    } finally {
      unlisten();
    }
  });

  test("en and zh-CN i18n bundles preserve 100% key parity for all v2.1.1 additions", () => {
    const zhMaintKeys = Object.keys(TRANSLATIONS["zh-CN"].maintenance).sort();
    const enMaintKeys = Object.keys(TRANSLATIONS.en.maintenance).sort();
    expect(zhMaintKeys).toEqual(enMaintKeys);

    const zhPopKeys = Object.keys(TRANSLATIONS["zh-CN"].popover).sort();
    const enPopKeys = Object.keys(TRANSLATIONS.en.popover).sort();
    expect(zhPopKeys).toEqual(enPopKeys);
  });
});
