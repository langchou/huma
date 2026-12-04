import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import { __resetDemoStateForTests, humaApi } from "../ipc.ts";
import {
  __resetQuotaCacheForTests,
  CLOUDFLARE_R2_FREE_STORAGE_BYTES,
  CLOUDFLARE_R2_SAFE_CAP_BYTES,
  DEFAULT_GDRIVE_FREE_QUOTA_POLICY,
  DEFAULT_R2_FREE_QUOTA_POLICY,
  draftToQuotaPolicy,
  fetchRemoteQuotaCached,
  formatQuotaBytes,
  getCachedRemoteQuotasSnapshot,
  getQuotaMeterSummary,
  GOOGLE_DRIVE_FREE_STORAGE_BYTES,
  GOOGLE_DRIVE_SAFE_CAP_BYTES,
  invalidateCachedRemoteQuota,
  isGdriveRemote,
  isQuotaSupportedRemote,
  isR2Remote,
  isRemoteQuotaCacheFresh,
  QUOTA_CACHE_TTL_MS,
  quotaPolicyToDraft,
  resolveGoogleDriveCapacity,
} from "../quota-helpers.ts";
import type { RemoteQuotaReport } from "../types.ts";

function makeReport(overrides: Partial<RemoteQuotaReport> = {}): RemoteQuotaReport {
  return {
    remoteName: "origin",
    remoteUrl: "r2://huma-storage/main",
    kind: "s3",
    supported: true,
    measuredAt: "2026-12-03T02:00:00Z",
    manifestGeneration: 7,
    totalUsedBytes: 142_600_000,
    bundlesBytes: 48_200_000,
    bundleCount: 7,
    activeBundlesBytes: 19_400_000,
    supersededBundlesBytes: 28_800_000,
    supersededBundleCount: 5,
    blobsBytes: 94_382_000,
    blobCount: 18,
    referencedBlobsBytes: 79_182_000,
    orphanBlobsBytes: 15_200_000,
    orphanBlobCount: 3,
    manifestBytes: 18_000,
    reclaimableBytes: 44_000_000,
    activeRefCount: 2,
    oldestBlobAt: "2026-11-29T00:00:00Z",
    newestBundleAt: "2026-12-03T01:58:00Z",
    freeTier: {
      provider: "cloudflare-r2",
      storageLimitBytes: CLOUDFLARE_R2_FREE_STORAGE_BYTES,
      safeRecommendedCapBytes: CLOUDFLARE_R2_SAFE_CAP_BYTES,
      classALimitMonthly: 1_000_000,
      classBLimitMonthly: 10_000_000,
      usagePercent: 1.43,
    },
    policy: DEFAULT_R2_FREE_QUOTA_POLICY,
    capUsagePercent: 1.5,
    overWarning: false,
    overCap: false,
    unfetchedRefs: [],
    ...overrides,
  };
}

describe("formatQuotaBytes", () => {
  test("formats decimal SI units aligned with Cloudflare R2 billing", () => {
    expect(formatQuotaBytes(0)).toBe("0 B");
    expect(formatQuotaBytes(null)).toBe("0 B");
    expect(formatQuotaBytes(-10)).toBe("0 B");
    expect(formatQuotaBytes(512)).toBe("512 B");
    expect(formatQuotaBytes(18_000)).toBe("18 KB");
    expect(formatQuotaBytes(142_600_000)).toBe("142.6 MB");
    expect(formatQuotaBytes(CLOUDFLARE_R2_SAFE_CAP_BYTES)).toBe("9.5 GB");
    expect(formatQuotaBytes(CLOUDFLARE_R2_FREE_STORAGE_BYTES)).toBe("10 GB");
    expect(formatQuotaBytes(1_250_000_000_000)).toBe("1.25 TB");
    expect(formatQuotaBytes(30_000_000_000_000)).toBe("30 TB");
    expect(formatQuotaBytes(32_985_348_833_280)).toBe("32.99 TB");
  });
});

describe("remote provider capability detection", () => {
  test("identifies object-store remotes eligible for quota & rotation", () => {
    expect(isQuotaSupportedRemote({ kind: "s3", providerHint: "r2" })).toBe(true);
    expect(isQuotaSupportedRemote({ kind: "cf-r2", providerHint: "cf-r2" })).toBe(true);
    expect(isQuotaSupportedRemote({ kind: "gdrive", providerHint: "gdrive" })).toBe(true);
    expect(isQuotaSupportedRemote({ kind: "s3", providerHint: "s3" })).toBe(true);
    expect(isQuotaSupportedRemote({ kind: "webdav", providerHint: "webdav" })).toBe(true);
    expect(isQuotaSupportedRemote({ kind: "git", providerHint: "git-remote" })).toBe(false);
    expect(isQuotaSupportedRemote({ kind: "git", providerHint: "local-folder" })).toBe(false);
    expect(isQuotaSupportedRemote({ kind: "rclone", providerHint: "rclone" })).toBe(true);
  });

  test("identifies Cloudflare R2 and Google Drive remotes by provider, kind, or URL scheme", () => {
    expect(isR2Remote({ kind: "s3", providerHint: "r2", url: "r2://bucket/main" })).toBe(true);
    expect(isR2Remote({ kind: "cf-r2", providerHint: "cf-r2", url: "cf-r2://bucket" })).toBe(true);
    expect(isR2Remote({ kind: "s3", providerHint: "s3", url: "s3://aws-bucket/main" })).toBe(false);

    expect(isGdriveRemote({ kind: "gdrive", providerHint: "gdrive", url: "gdrive://HumaSync" })).toBe(true);
    expect(isGdriveRemote({ kind: "gdrive", providerHint: "gdrive", url: "gdrive://appDataFolder" })).toBe(true);
    expect(isGdriveRemote({ kind: "s3", providerHint: "r2", url: "r2://bucket" })).toBe(false);
  });
});

describe("getQuotaMeterSummary", () => {
  test("computes normal R2 capacity summary with compact label", () => {
    const summary = getQuotaMeterSummary(makeReport());
    expect(summary.hasCap).toBe(true);
    expect(summary.capBytes).toBe(CLOUDFLARE_R2_SAFE_CAP_BYTES);
    expect(summary.tone).toBe("normal");
    expect(summary.displayPercent).toBe(1.5);
    expect(summary.barPercent).toBe(1.5);
    expect(summary.compactLabel).toBe("142.6 MB / 9.5 GB");
  });

  test("switches to warn and danger tones and clamps bar width at 100%", () => {
    const warnSummary = getQuotaMeterSummary(
      makeReport({
        totalUsedBytes: 8_075_000_000,
        capUsagePercent: 85,
        overWarning: true,
        overCap: false,
      }),
    );
    expect(warnSummary.tone).toBe("warn");
    expect(warnSummary.barPercent).toBe(85);

    const overSummary = getQuotaMeterSummary(
      makeReport({
        totalUsedBytes: 9_975_000_000,
        capUsagePercent: 105,
        overWarning: true,
        overCap: true,
      }),
    );
    expect(overSummary.tone).toBe("danger");
    expect(overSummary.displayPercent).toBe(105);
    expect(overSummary.barPercent).toBe(100);
  });

  test("handles unlimited S3/WebDAV remotes without free-tier limits cleanly", () => {
    const unlimited = getQuotaMeterSummary(
      makeReport({
        totalUsedBytes: 250_000_000,
        freeTier: null,
        policy: { preset: "unlimited", maxBytes: null, onExceed: "warn" },
        capUsagePercent: null,
        overWarning: false,
        overCap: false,
      }),
    );
    expect(unlimited.hasCap).toBe(false);
    expect(unlimited.capBytes).toBeNull();
    expect(unlimited.displayPercent).toBeNull();
    expect(unlimited.compactLabel).toBe("250 MB");
  });

  test("surfaces real 30 TB Google Drive capacity and auto-upgrades legacy 14 GB gdrive-free cap", () => {
    const thirtyTb = 30_000_000_000_000;
    const paidDriveReport = makeReport({
      remoteUrl: "rclone://huma-gdrive/HumaSync",
      kind: "rclone",
      totalUsedBytes: 142_600_000,
      freeTier: null,
      providerTotalBytes: thirtyTb,
      providerUsedBytes: 1_500_000_000_000,
      providerFreeBytes: 28_500_000_000_000,
      providerUnlimited: false,
      providerQuota: {
        provider: "google-drive",
        totalBytes: thirtyTb,
        usedBytes: 1_500_000_000_000,
        freeBytes: 28_500_000_000_000,
        unlimited: false,
        source: "rclone-about",
      },
      policy: { preset: "custom", maxBytes: thirtyTb, warnPercent: 80, onExceed: "rotate" },
      capUsagePercent: (142_600_000 / thirtyTb) * 100,
      overWarning: false,
      overCap: false,
    });

    const summary = getQuotaMeterSummary(paidDriveReport);
    expect(summary.hasCap).toBe(true);
    expect(summary.capBytes).toBe(thirtyTb);
    expect(summary.providerTotalBytes).toBe(thirtyTb);
    expect(summary.compactLabel).toBe("142.6 MB / 30 TB");
    expect(summary.tone).toBe("normal");

    const capInfo = resolveGoogleDriveCapacity(paidDriveReport);
    expect(capInfo.totalBytes).toBe(thirtyTb);
    expect(capInfo.formattedTotal).toBe("30 TB");
    expect(capInfo.isFreeTier).toBe(false);
    expect(capInfo.unlimited).toBe(false);

    // Existing remote previously saved with default `gdrive-free` (14 GB cap) whose real Drive is 30 TB
    const legacySaved30Tb = makeReport({
      remoteUrl: "rclone://huma-gdrive/HumaSync",
      kind: "rclone",
      totalUsedBytes: 20_000_000_000, // 20 GB (> 14 GB legacy cap, tiny fraction of 30 TB)
      freeTier: {
        provider: "google-drive",
        storageLimitBytes: GOOGLE_DRIVE_FREE_STORAGE_BYTES,
        safeRecommendedCapBytes: GOOGLE_DRIVE_SAFE_CAP_BYTES,
        usagePercent: 133.3,
      },
      providerTotalBytes: thirtyTb,
      providerUsedBytes: 25_000_000_000,
      providerUnlimited: false,
      policy: DEFAULT_GDRIVE_FREE_QUOTA_POLICY,
      capUsagePercent: 142.9,
      overWarning: true,
      overCap: true,
    });

    const upgraded = getQuotaMeterSummary(legacySaved30Tb);
    expect(upgraded.capBytes).toBe(thirtyTb);
    expect(upgraded.compactLabel).toBe("20 GB / 30 TB");
    expect(upgraded.tone).toBe("normal");

    // Unlimited Google Workspace account (no finite limit)
    const unlimitedWorkspace = makeReport({
      remoteUrl: "gdrive://HumaSync",
      kind: "gdrive",
      totalUsedBytes: 500_000_000,
      freeTier: null,
      providerTotalBytes: null,
      providerUsedBytes: 50_000_000_000,
      providerUnlimited: true,
      policy: { preset: "unlimited", maxBytes: null, warnPercent: 80, onExceed: "warn" },
      capUsagePercent: null,
      overWarning: false,
      overCap: false,
    });

    const unlSummary = getQuotaMeterSummary(unlimitedWorkspace);
    expect(unlSummary.hasCap).toBe(false);
    expect(unlSummary.capBytes).toBeNull();
    expect(unlSummary.providerUnlimited).toBe(true);
    expect(unlSummary.compactLabel).toBe("500 MB");

    const unlCap = resolveGoogleDriveCapacity(unlimitedWorkspace);
    expect(unlCap.unlimited).toBe(true);
    expect(unlCap.isFreeTier).toBe(false);
    expect(unlCap.formattedTotal).toBeNull();
  });
});

describe("quota editor draft conversion & clamping", () => {
  test("round-trips r2-free, custom GB, and unlimited presets safely", () => {
    const r2Draft = quotaPolicyToDraft(undefined, true);
    expect(r2Draft.preset).toBe("r2-free");
    expect(draftToQuotaPolicy(r2Draft).maxBytes).toBe(CLOUDFLARE_R2_SAFE_CAP_BYTES);

    const customPolicy = draftToQuotaPolicy({
      preset: "custom",
      customGb: "4.5",
      warnPercent: 120,
      onExceed: "block",
      compactBundles: true,
      keepRecentBundles: 0,
      pruneOrphanBlobs: true,
      evictOldestBlobs: true,
      maxAgeDays: "30",
      targetPercent: 10,
    });
    expect(customPolicy).toEqual({
      preset: "custom",
      maxBytes: 4_500_000_000,
      warnPercent: 99,
      onExceed: "block",
      rotate: {
        compactBundles: true,
        keepRecentBundles: 1,
        pruneOrphanBlobs: true,
        evictOldestBlobs: true,
        maxAgeDays: 30,
        targetPercent: 20,
      },
    });

    const unlimitedPolicy = draftToQuotaPolicy({
      ...r2Draft,
      preset: "unlimited",
      maxAgeDays: "",
    });
    expect(unlimitedPolicy.maxBytes).toBeNull();
    expect(unlimitedPolicy.rotate?.maxAgeDays).toBeNull();

    const gdriveDraft = quotaPolicyToDraft(undefined, "gdrive-free");
    expect(gdriveDraft.preset).toBe("gdrive-free");
    expect(gdriveDraft.customGb).toBe("14");
    expect(draftToQuotaPolicy(gdriveDraft).maxBytes).toBe(GOOGLE_DRIVE_SAFE_CAP_BYTES);

    const gdriveSummary = getQuotaMeterSummary(
      makeReport({
        remoteUrl: "gdrive://HumaSync",
        kind: "gdrive",
        totalUsedBytes: 1_400_000_000,
        freeTier: {
          provider: "google-drive",
          storageLimitBytes: GOOGLE_DRIVE_FREE_STORAGE_BYTES,
          safeRecommendedCapBytes: GOOGLE_DRIVE_SAFE_CAP_BYTES,
          usagePercent: 9.33,
        },
        policy: DEFAULT_GDRIVE_FREE_QUOTA_POLICY,
        capUsagePercent: 10,
      }),
    );
    expect(gdriveSummary.capBytes).toBe(GOOGLE_DRIVE_SAFE_CAP_BYTES);
    expect(gdriveSummary.compactLabel).toBe("1.4 GB / 14 GB");
  });
});

describe("quota & rotate browser-preview IPC mocks", () => {
  beforeEach(() => {
    __resetDemoStateForTests();
    __resetQuotaCacheForTests();
  });

  afterEach(() => {
    __resetDemoStateForTests();
    __resetQuotaCacheForTests();
  });

  test("supports getRemoteQuota, setRemoteQuota, dry-run preview, and live rotate", async () => {
    const initial = await humaApi.getRemoteQuota("origin");
    expect(initial.supported).toBe(true);
    expect(initial.freeTier?.storageLimitBytes).toBe(CLOUDFLARE_R2_FREE_STORAGE_BYTES);
    expect(initial.reclaimableBytes).toBeGreaterThan(0);

    const dry = await humaApi.rotateRemote({ remoteName: "origin", dryRun: true });
    expect(dry.dryRun).toBe(true);
    expect(dry.freedBytes).toBeGreaterThan(0);
    expect(dry.afterBytes).toBeLessThan(dry.beforeBytes);

    // P0 #2: Explicit false flags suppress compaction, orphan pruning, and eviction in dry-run
    const dryDisabled = await humaApi.rotateRemote({
      remoteName: "origin",
      dryRun: true,
      compactBundles: false,
      pruneOrphanBlobs: false,
      evictOldestBlobs: false,
    });
    expect(dryDisabled.bundlesRemoved).toBe(0);
    expect(dryDisabled.orphanBlobsRemoved).toBe(0);
    expect(dryDisabled.evictedBlobsRemoved).toBe(0);
    expect(dryDisabled.freedBytes).toBe(0);

    // Dry-run must not mutate stored usage
    const afterDry = await humaApi.getRemoteQuota("origin");
    expect(afterDry.totalUsedBytes).toBe(initial.totalUsedBytes);

    const saved = await humaApi.setRemoteQuota("origin", {
      preset: "custom",
      maxBytes: 5_000_000_000,
      warnPercent: 75,
      onExceed: "rotate",
      rotate: {
        compactBundles: true,
        keepRecentBundles: 2,
        pruneOrphanBlobs: true,
        evictOldestBlobs: false,
        targetPercent: 80,
      },
    });
    expect(saved.maxBytes).toBe(5_000_000_000);

    const rotated = await humaApi.rotateRemote({ remoteName: "origin", dryRun: false });
    expect(rotated.dryRun).toBe(false);
    expect(rotated.freedBytes).toBeGreaterThan(0);
    expect(rotated.quotaAfter.totalUsedBytes).toBe(rotated.afterBytes);
    expect(rotated.quotaAfter.reclaimableBytes).toBe(0);
  });

  test("zero-reload quota cache avoids redundant IPC calls across simulated tab switches while forceRefresh bypasses cache", async () => {
    const calls: Array<{ name: string; forceRefresh?: boolean }> = [];
    let measuredBytes = 100_000_000;

    const fetcher = async (name: string, options?: { forceRefresh?: boolean }) => {
      calls.push({ name, forceRefresh: options?.forceRefresh });
      measuredBytes += 25_000_000;
      return makeReport({
        remoteName: name,
        totalUsedBytes: measuredBytes,
        cachedAt: new Date().toISOString(),
        fromCache: !options?.forceRefresh,
      });
    };

    const t0 = 1_700_000_000_000;
    // Initial mount fetches once
    const first = await fetchRemoteQuotaCached("origin", fetcher, { nowMs: t0 });
    expect(first.fromMemoryCache).toBe(false);
    expect(first.report.totalUsedBytes).toBe(125_000_000);
    expect(calls).toEqual([{ name: "origin", forceRefresh: false }]);
    expect(isRemoteQuotaCacheFresh("origin", t0 + 30_000)).toBe(true);
    expect(getCachedRemoteQuotasSnapshot().origin?.totalUsedBytes).toBe(125_000_000);

    // Simulated remounts / tab switches within 5-minute TTL hit memory cache with 0 IPC calls
    const second = await fetchRemoteQuotaCached("origin", fetcher, { nowMs: t0 + 60_000 });
    const third = await fetchRemoteQuotaCached("origin", fetcher, { nowMs: t0 + 180_000 });
    expect(second.fromMemoryCache).toBe(true);
    expect(third.fromMemoryCache).toBe(true);
    expect(second.report.totalUsedBytes).toBe(125_000_000);
    expect(calls.length).toBe(1);

    // Manual refresh button explicitly bypasses cache with forceRefresh: true
    const forced = await fetchRemoteQuotaCached("origin", fetcher, {
      forceRefresh: true,
      nowMs: t0 + 190_000,
    });
    expect(forced.fromMemoryCache).toBe(false);
    expect(forced.report.totalUsedBytes).toBe(150_000_000);
    expect(calls).toEqual([
      { name: "origin", forceRefresh: false },
      { name: "origin", forceRefresh: true },
    ]);

    // Stale entry (> 5 minutes) refreshes automatically while keeping prior values available beforehand
    expect(isRemoteQuotaCacheFresh("origin", t0 + 190_000 + QUOTA_CACHE_TTL_MS + 1)).toBe(false);
    const staleRefresh = await fetchRemoteQuotaCached("origin", fetcher, {
      nowMs: t0 + 190_000 + QUOTA_CACHE_TTL_MS + 1,
    });
    expect(staleRefresh.fromMemoryCache).toBe(false);
    expect(staleRefresh.report.totalUsedBytes).toBe(175_000_000);
    expect(calls.length).toBe(3);

    // Invalidating a single remote forces next call to refetch
    invalidateCachedRemoteQuota("origin");
    expect(isRemoteQuotaCacheFresh("origin", t0 + 190_000 + QUOTA_CACHE_TTL_MS + 2)).toBe(false);

    // Demo IPC mock accepts optional { forceRefresh } flag and reports fromCache/cachedAt
    const demoCached = await humaApi.getRemoteQuota("origin", { forceRefresh: false });
    expect(demoCached.supported).toBe(true);
    expect(typeof demoCached.cachedAt).toBe("string");
    expect(demoCached.fromCache).toBe(true);

    const demoForced = await humaApi.getRemoteQuota("origin", { forceRefresh: true });
    expect(demoForced.fromCache).toBe(false);
    expect(typeof demoForced.cachedAt).toBe("string");
  });
});
