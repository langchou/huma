import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { formatActivityDelta } from "../activity.ts";
import { getTranslations, TRANSLATIONS } from "../i18n.ts";
import { __resetDemoStateForTests, humaApi } from "../ipc.ts";
import {
  __resetQuotaCacheForTests,
  CLOUDFLARE_R2_FREE_STORAGE_BYTES,
  CLOUDFLARE_R2_SAFE_CAP_BYTES,
  DEFAULT_GDRIVE_FREE_QUOTA_POLICY,
  DEFAULT_R2_FREE_QUOTA_POLICY,
  formatPackfileSummary,
  getQuotaMeterSummary,
  GOOGLE_DRIVE_FREE_STORAGE_BYTES,
  GOOGLE_DRIVE_SAFE_CAP_BYTES,
  resolveOverviewQuotaDisplay,
  type OverviewProviderIconKind,
} from "../quota-helpers.ts";
import type { ConfiguredRemote, RemoteQuotaReport } from "../types.ts";

function makeRemote(overrides: Partial<ConfiguredRemote> = {}): ConfiguredRemote {
  return {
    name: "origin",
    url: "rclone://huma-gdrive/HumaSync",
    kind: "rclone",
    providerHint: "rclone",
    hasStoredCredentials: true,
    hasEncryptionPassphrase: false,
    isDefault: true,
    updatedAt: "2026-12-04T02:00:00Z",
    ...overrides,
  };
}

function makeReport(overrides: Partial<RemoteQuotaReport> = {}): RemoteQuotaReport {
  return {
    remoteName: "origin",
    remoteUrl: "rclone://huma-gdrive/HumaSync",
    kind: "rclone",
    supported: true,
    measuredAt: "2026-12-04T02:00:00Z",
    manifestGeneration: 4,
    totalUsedBytes: 4_500_000,
    bundlesBytes: 0,
    bundleCount: 0,
    activeBundlesBytes: 0,
    supersededBundlesBytes: 0,
    supersededBundleCount: 0,
    blobsBytes: 0,
    blobCount: 0,
    referencedBlobsBytes: 0,
    orphanBlobsBytes: 0,
    orphanBlobCount: 0,
    manifestBytes: 4_000,
    reclaimableBytes: 0,
    activeRefCount: 1,
    freeTier: null,
    policy: { preset: "unlimited", maxBytes: null, warnPercent: 80, onExceed: "warn" },
    capUsagePercent: null,
    overWarning: false,
    overCap: false,
    unfetchedRefs: [],
    ...overrides,
  };
}

describe("Overview quota card subtitle & concise provider pill (v2.1.0)", () => {
  const trZh = getTranslations("zh-CN");
  const trEn = getTranslations("en");

  test("paid 32.99 TB Google Drive never appends '· origin' and never duplicates '32.99 TB' in pill", () => {
    const capBytes = 32_985_348_833_280; // formats to "32.99 TB"
    const remote = makeRemote({
      name: "origin",
      url: "rclone://huma-gdrive/HumaSync",
      kind: "rclone",
      providerHint: "rclone",
      quota: DEFAULT_GDRIVE_FREE_QUOTA_POLICY,
    });
    const report = makeReport({
      totalUsedBytes: 4_500_000,
      providerTotalBytes: capBytes,
      providerUsedBytes: 120_000_000_000,
      providerUnlimited: false,
      // Even when a legacy freeTier struct lingers on a 32.99 TB Workspace Drive, pill stays "Google Drive"
      freeTier: {
        provider: "google-drive",
        storageLimitBytes: GOOGLE_DRIVE_FREE_STORAGE_BYTES,
        safeRecommendedCapBytes: GOOGLE_DRIVE_SAFE_CAP_BYTES,
        usagePercent: 0.03,
      },
      policy: DEFAULT_GDRIVE_FREE_QUOTA_POLICY,
    });
    const summary = getQuotaMeterSummary(report);
    const displayZh = resolveOverviewQuotaDisplay(remote, report, summary, trZh);
    const displayEn = resolveOverviewQuotaDisplay(remote, report, summary, trEn);

    expect(displayZh.subtitle).toBe("4.5 MB / 32.99 TB");
    expect(displayZh.subtitle).not.toContain("·");
    expect(displayZh.subtitle).not.toContain("origin");
    expect(displayZh.subtitleTooltip).toContain("origin");
    expect(displayZh.subtitleTooltip).toContain("4.5 MB / 32.99 TB");
    expect(displayZh.subtitleTooltip).toContain("rclone://huma-gdrive/HumaSync");

    expect(displayZh.providerBadge).not.toBeNull();
    expect(displayZh.providerBadge?.icon).toBe("gdrive");
    expect(displayZh.providerBadge?.label).toBe("Google Drive");
    expect(displayZh.providerBadge?.label).not.toContain("32.99 TB");
    expect(displayZh.providerBadge?.tooltip).toContain("32.99 TB");

    expect(displayEn.subtitle).toBe("4.5 MB / 32.99 TB");
    expect(displayEn.providerBadge?.label).toBe("Google Drive");
    expect(displayEn.providerBadge?.label).not.toContain("32.99 TB");
  });

  test("free-tier Google Drive and Cloudflare R2 use concise capacity pills", () => {
    const gdriveFreeRemote = makeRemote({
      name: "gdrive-main",
      url: "gdrive://HumaSync",
      kind: "gdrive",
      providerHint: "gdrive",
      quota: DEFAULT_GDRIVE_FREE_QUOTA_POLICY,
    });
    const gdriveFreeReport = makeReport({
      remoteName: "gdrive-main",
      remoteUrl: "gdrive://HumaSync",
      kind: "gdrive",
      totalUsedBytes: 1_400_000_000,
      providerTotalBytes: GOOGLE_DRIVE_FREE_STORAGE_BYTES,
      freeTier: {
        provider: "google-drive",
        storageLimitBytes: GOOGLE_DRIVE_FREE_STORAGE_BYTES,
        safeRecommendedCapBytes: GOOGLE_DRIVE_SAFE_CAP_BYTES,
        usagePercent: 9.33,
      },
      policy: DEFAULT_GDRIVE_FREE_QUOTA_POLICY,
      capUsagePercent: 10,
    });
    const gdDisplay = resolveOverviewQuotaDisplay(
      gdriveFreeRemote,
      gdriveFreeReport,
      getQuotaMeterSummary(gdriveFreeReport),
      trZh,
    );
    expect(gdDisplay.subtitle).toBe("1.4 GB / 14 GB");
    expect(gdDisplay.subtitle).not.toContain("·");
    expect(gdDisplay.providerBadge?.icon).toBe("gdrive");
    expect(gdDisplay.providerBadge?.label).toBe("Drive 15 GB");

    const r2FreeRemote = makeRemote({
      name: "origin",
      url: "r2://huma-storage/main",
      kind: "s3",
      providerHint: "r2",
      quota: DEFAULT_R2_FREE_QUOTA_POLICY,
    });
    const r2FreeReport = makeReport({
      remoteName: "origin",
      remoteUrl: "r2://huma-storage/main",
      kind: "s3",
      totalUsedBytes: 142_600_000,
      freeTier: {
        provider: "cloudflare-r2",
        storageLimitBytes: CLOUDFLARE_R2_FREE_STORAGE_BYTES,
        safeRecommendedCapBytes: CLOUDFLARE_R2_SAFE_CAP_BYTES,
        usagePercent: 1.43,
      },
      policy: DEFAULT_R2_FREE_QUOTA_POLICY,
      capUsagePercent: 1.5,
    });
    const r2Display = resolveOverviewQuotaDisplay(
      r2FreeRemote,
      r2FreeReport,
      getQuotaMeterSummary(r2FreeReport),
      trEn,
    );
    expect(r2Display.subtitle).toBe("142.6 MB / 9.5 GB");
    expect(r2Display.subtitle).not.toContain("·");
    expect(r2Display.providerBadge?.icon).toBe("r2");
    expect(r2Display.providerBadge?.label).toBe("R2 10 GB");
  });

  test("maps S3, OSS, WebDAV, Enterprise, Local, rclone, and empty remote cleanly", () => {
    const cases: Array<{
      remote: ConfiguredRemote;
      expectedIcon: OverviewProviderIconKind;
      expectedEn: string;
      expectedZh: string;
    }> = [
      {
        remote: makeRemote({ url: "s3://bucket/huma", kind: "s3", providerHint: "s3" }),
        expectedIcon: "s3",
        expectedEn: "S3",
        expectedZh: "S3",
      },
      {
        remote: makeRemote({ url: "oss://bucket/huma", kind: "oss", providerHint: "oss" }),
        expectedIcon: "oss",
        expectedEn: "OSS",
        expectedZh: "OSS",
      },
      {
        remote: makeRemote({
          url: "webdavs://nas.example/huma",
          kind: "webdav",
          providerHint: "webdav",
        }),
        expectedIcon: "webdav",
        expectedEn: "WebDAV",
        expectedZh: "WebDAV",
      },
      {
        remote: makeRemote({
          url: "huma-server://huma.corp.example",
          kind: "huma-server",
          providerHint: "huma-server",
        }),
        expectedIcon: "enterprise",
        expectedEn: "Enterprise",
        expectedZh: "企业版",
      },
      {
        remote: makeRemote({
          url: "/Users/dev/Dropbox/Huma",
          kind: "local",
          providerHint: "local-folder",
        }),
        expectedIcon: "local",
        expectedEn: "Local",
        expectedZh: "本地目录",
      },
      {
        remote: makeRemote({
          url: "rclone://dropbox/Huma",
          kind: "rclone",
          providerHint: "rclone",
        }),
        expectedIcon: "rclone",
        expectedEn: "rclone",
        expectedZh: "rclone",
      },
    ];

    for (const c of cases) {
      const en = resolveOverviewQuotaDisplay(c.remote, null, null, trEn);
      const zh = resolveOverviewQuotaDisplay(c.remote, null, null, trZh);
      expect(en.providerBadge?.icon).toBe(c.expectedIcon);
      expect(en.providerBadge?.label).toBe(c.expectedEn);
      expect(zh.providerBadge?.label).toBe(c.expectedZh);
      expect(en.subtitle).toBe(c.remote.name);
      expect(en.subtitle).not.toContain("·");
    }

    const noRemote = resolveOverviewQuotaDisplay(null, null, null, trEn);
    expect(noRemote.providerBadge).toBeNull();
    expect(noRemote.subtitle).toBe(trEn.popover.quotaNoRemote);
  });
});

describe("Activity chart semantic delta caption", () => {
  const trZh = getTranslations("zh-CN");
  const trEn = getTranslations("en");

  test("replaces cryptic bare '-4' with explicit localized comparison text and tooltip", () => {
    const dayNeg = formatActivityDelta(
      { mode: "day", delta: -4, currentTotal: 0, previousAtSamePoint: 4 },
      trZh,
    );
    expect(dayNeg?.label).toBe("较昨日 -4");
    expect(dayNeg?.label).not.toBe("-4");
    expect(dayNeg?.tooltip).toContain("0");
    expect(dayNeg?.tooltip).toContain("4");

    const dayNegEn = formatActivityDelta(
      { mode: "day", delta: -4, currentTotal: 0, previousAtSamePoint: 4 },
      trEn,
    );
    expect(dayNegEn?.label).toBe("-4 vs yesterday");

    const dayPosEn = formatActivityDelta(
      { mode: "day", delta: 3, currentTotal: 5, previousAtSamePoint: 2 },
      trEn,
    );
    expect(dayPosEn?.label).toBe("+3 vs yesterday");

    const weekNegZh = formatActivityDelta(
      { mode: "week", delta: -2, currentTotal: 3, previousAtSamePoint: 5 },
      trZh,
    );
    expect(weekNegZh?.label).toBe("较上周 -2");

    const weekSameEn = formatActivityDelta(
      { mode: "week", delta: 0, currentTotal: 6, previousAtSamePoint: 6 },
      trEn,
    );
    expect(weekSameEn?.label).toBe("Same as last week");

    // Zero activity in both periods suppresses unnecessary noise
    expect(
      formatActivityDelta({ mode: "day", delta: 0, currentTotal: 0, previousAtSamePoint: 0 }, trZh),
    ).toBeNull();
  });
});

describe("Overview Bento & Popover CSS overflow hardening", () => {
  test("enforces min-width: 0, overflow: hidden, and pill max-width: 100% safety in CSS", () => {
    const appCss = readFileSync(resolve(import.meta.dir, "../../styles/app.css"), "utf-8");
    const popoverCss = readFileSync(resolve(import.meta.dir, "../../styles/popover.css"), "utf-8");
    const overviewTsx = readFileSync(
      resolve(import.meta.dir, "../../views/OverviewView.tsx"),
      "utf-8",
    );
    const visualsTsx = readFileSync(
      resolve(import.meta.dir, "../../components/EditorialVisuals.tsx"),
      "utf-8",
    );

    const heroGrid = /\.overview-hero-grid\s*\{([^}]+)\}/.exec(appCss)?.[1] ?? "";
    expect(heroGrid).toContain("minmax(0, 1.25fr) minmax(0, 1fr)");

    const sidePair = /\.bento-side-pair\s*\{([^}]+)\}/.exec(appCss)?.[1] ?? "";
    expect(sidePair).toContain("min-width: 0;");
    expect(sidePair).toContain("overflow: hidden;");

    const kpiCard = /\.bento-kpi-card\s*\{([^}]+)\}/.exec(appCss)?.[1] ?? "";
    expect(kpiCard).toContain("min-width: 0;");
    expect(kpiCard).toContain("overflow: hidden;");

    const kpiFoot = /\.bento-kpi-foot\s*\{([^}]+)\}/.exec(appCss)?.[1] ?? "";
    expect(kpiFoot).toContain("min-width: 0;");
    expect(kpiFoot).toContain("overflow: hidden;");

    const kpiPill = /\.bento-kpi-foot\s+\.pill\s*\{([^}]+)\}/.exec(appCss)?.[1] ?? "";
    expect(kpiPill).toContain("max-width: 100%;");
    expect(kpiPill).toContain("min-width: 0;");
    expect(kpiPill).toContain("overflow: hidden;");

    const popMiniLabel = /\.pop-mini-head\s+\.pop-card-label\s*\{([^}]+)\}/.exec(popoverCss)?.[1] ?? "";
    expect(popMiniLabel).toContain("min-width: 0;");
    expect(popMiniLabel).toContain("max-width: 100%;");

    // Provider pills inside OverviewView wrap their text in <span className="truncate">
    expect(overviewTsx).toContain('<span className="truncate">{quotaDisplay.providerBadge.label}</span>');
    // EditorialVisuals delegates delta caption to semantic formatActivityDelta
    expect(visualsTsx).toContain("formatActivityDelta(series, tr)");
  });
});

describe("Plan C (v2.1.0) packfile breakdown & compactLocalStorage IPC mock", () => {
  const trZh = getTranslations("zh-CN");
  const trEn = getTranslations("en");

  beforeEach(() => {
    __resetDemoStateForTests();
    __resetQuotaCacheForTests();
  });

  afterEach(() => {
    __resetDemoStateForTests();
    __resetQuotaCacheForTests();
  });

  test("formats Plan C packfile summary cleanly in zh-CN and en", () => {
    expect(
      formatPackfileSummary({ packfileCount: 18, packfilesBytes: 142_000_000 }, trZh),
    ).toBe("大包容器: 18 个 (142 MB)");
    expect(
      formatPackfileSummary({ packfileCount: 18, packfilesBytes: 142_000_000 }, trEn),
    ).toBe("Packfiles: 18 (142 MB)");
    expect(formatPackfileSummary({ packfileCount: 0, packfilesBytes: 0 }, trEn)).toBeNull();
    expect(formatPackfileSummary({}, trZh)).toBeNull();
  });

  test("demo getRemoteQuota exposes Plan C packfilesBytes & packfileCount", async () => {
    const quota = await humaApi.getRemoteQuota("origin");
    expect(quota.packfileCount).toBeGreaterThan(0);
    expect(quota.packfilesBytes).toBeGreaterThan(0);
  });

  test("compactLocalStorage dry-run previews without mutation and live run reclaims cleanly", async () => {
    const preview1 = await humaApi.compactLocalStorage({
      dryRun: true,
      keepRecentHours: 24,
      pruneOrphanCas: true,
    });
    expect(preview1.dryRun).toBe(true);
    expect(preview1.snapshotsRemoved).toBeGreaterThan(0);
    expect(preview1.identicalSnapshotsRemoved).toBeGreaterThan(0);
    expect(preview1.outboxEventsPruned).toBeGreaterThan(0);
    expect(preview1.orphanPacksRemoved).toBeGreaterThan(0);
    expect(preview1.orphanChunksRemoved).toBeGreaterThan(0);
    expect(preview1.bytesReclaimed).toBeGreaterThan(0);

    // Second dry-run must be idempotent (dry-run never mutates local state)
    const preview2 = await humaApi.compactLocalStorage({
      dryRun: true,
      keepRecentHours: 24,
      pruneOrphanCas: true,
    });
    expect(preview2).toEqual(preview1);

    // Dry-run with pruneOrphanCas: false leaves orphan packs/chunks untouched
    const noOrphanPreview = await humaApi.compactLocalStorage({
      dryRun: true,
      keepRecentHours: 24,
      pruneOrphanCas: false,
    });
    expect(noOrphanPreview.orphanPacksRemoved).toBe(0);
    expect(noOrphanPreview.orphanChunksRemoved).toBe(0);
    expect(noOrphanPreview.snapshotsRemoved).toBe(preview1.snapshotsRemoved);

    // Live execution applies coalescing and clears reclaimable pool
    const applied = await humaApi.compactLocalStorage({
      dryRun: false,
      keepRecentHours: 24,
      pruneOrphanCas: true,
    });
    expect(applied.dryRun).toBe(false);
    expect(applied.snapshotsRemoved).toBe(preview1.snapshotsRemoved);
    expect(applied.identicalSnapshotsRemoved).toBe(preview1.identicalSnapshotsRemoved);
    expect(applied.outboxEventsPruned).toBe(preview1.outboxEventsPruned);
    expect(applied.bytesReclaimed).toBe(preview1.bytesReclaimed);

    // Subsequent dry-run sees a clean compact store
    const afterClean = await humaApi.compactLocalStorage({
      dryRun: true,
      keepRecentHours: 24,
      pruneOrphanCas: true,
    });
    expect(afterClean.snapshotsRemoved).toBe(0);
    expect(afterClean.identicalSnapshotsRemoved).toBe(0);
    expect(afterClean.outboxEventsPruned).toBe(0);
    expect(afterClean.orphanPacksRemoved).toBe(0);
    expect(afterClean.orphanChunksRemoved).toBe(0);
    expect(afterClean.bytesReclaimed).toBe(0);
  });
});

describe("v2.1.0 i18n en <-> zh-CN full parity", () => {
  function flattenSchema(obj: unknown, prefix = ""): Record<string, string> {
    const out: Record<string, string> = {};
    if (obj && typeof obj === "object" && !Array.isArray(obj)) {
      for (const [k, v] of Object.entries(obj as Record<string, unknown>)) {
        const path = prefix ? `${prefix}.${k}` : k;
        if (v && typeof v === "object" && !Array.isArray(v)) {
          Object.assign(out, flattenSchema(v, path));
        } else {
          out[path] = Array.isArray(v) ? `array(${v.length})` : typeof v;
        }
      }
    }
    return out;
  }

  test("en and zh-CN bundles have 100% key and value-type parity including v2.1.0 keys", () => {
    const zh = flattenSchema(TRANSLATIONS["zh-CN"]);
    const en = flattenSchema(TRANSLATIONS.en);
    expect(Object.keys(zh).sort()).toEqual(Object.keys(en).sort());
    expect(zh).toEqual(en);
    expect(zh["migration.localOptimizeTitle"]).toBe("string");
    expect(zh["maintenance.packfilesLabel"]).toBe("string");
    expect(zh["popover.deltaVsYesterday"]).toBe("function");
    expect(zh["quota.overviewGdrivePill"]).toBe("string");
  });
});
