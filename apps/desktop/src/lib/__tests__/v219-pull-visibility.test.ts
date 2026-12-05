import { afterEach, describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { getDaemonIndicator } from "../../components/Sidebar.tsx";
import {
  emptyWizard,
  resolveRemoteSavePlan,
  wizardFromRemote,
} from "../../views/RemotesView.tsx";
import { buildUnifiedSessions } from "../../views/SessionsView.tsx";
import { TRANSLATIONS } from "../i18n.ts";
import { __resetDemoStateForTests, humaApi, subscribeEvent } from "../ipc.ts";
import {
  computeHonestSyncCoverage,
  computePullProgressPercent,
  extractSyncOutcomeCounts,
  formatOverviewPullStripText,
  formatPopoverPullLaneText,
  formatPopoverPullSummary,
  formatPopoverUploadLaneText,
  isDaemonPulling,
  isDaemonUploading,
  resolvePopoverHeroMetric,
} from "../quota-helpers.ts";
import {
  buildLocalDeviceSet,
  countDistinctRemoteDevices,
  formatRemoteDeviceLabel,
  matchesSessionDeviceFilter,
  resolveSessionDeviceOrigin,
} from "../session-helpers.ts";
import type {
  ConfiguredRemote,
  DaemonStatusReport,
  ListSessionsResult,
  PullProgressReport,
  SessionHeadSummary,
  SessionSummary,
  SyncPulledEvent,
} from "../types.ts";

const SRC_ROOT = resolve(import.meta.dir, "../..");

function makeDaemon(
  overrides: Partial<NonNullable<DaemonStatusReport["state"]>> = {},
): DaemonStatusReport {
  return {
    running: true,
    stalePidCleaned: false,
    pid: 4242,
    logPath: "/tmp/huma-sync.log",
    state: {
      status: "running",
      pid: 4242,
      startedAt: "2026-12-05T08:00:00Z",
      stoppedAt: null,
      intervalMs: 15_000,
      remoteName: "origin",
      autoPush: true,
      totalTicks: 40,
      totalCommits: 18,
      totalSyncs: 12,
      lastTickAt: "2026-12-05T10:02:00Z",
      lastSync: null,
      lastError: null,
      phase: "idle",
      paused: false,
      idleSeconds: 180,
      pendingUpload: false,
      pendingUploadCommits: 0,
      pendingUploadSessions: 0,
      lastActivityAt: "2026-12-05T10:01:00Z",
      lastUploadAt: "2026-12-05T10:01:00Z",
      trackedSessionsCount: 8,
      lastSyncNowNonce: null,
      lastPullAt: "2026-12-05T10:02:00Z",
      lastPullSessions: 2,
      lastPullTurns: 34,
      remoteSessionsCount: 4,
      remoteDevicesCount: 2,
      ...overrides,
    },
  };
}

function makePullProgress(overrides: Partial<PullProgressReport> = {}): PullProgressReport {
  return {
    remoteName: "origin",
    stage: "downloading-packs",
    completedWaves: 3,
    totalWaves: 10,
    completedObjects: 48,
    totalObjects: 120,
    downloadedBytes: 64 * 1024 * 1024,
    totalBytes: 128 * 1024 * 1024,
    pulledEvents: 420,
    pulledSessions: 42,
    pulledTurns: 318,
    remoteDevices: 2,
    ...overrides,
  };
}

function makeHead(overrides: Partial<SessionHeadSummary> = {}): SessionHeadSummary {
  return {
    headId: "head-1",
    sessionId: "sess-1",
    ownerDeviceId: "jontys-mbp",
    harness: "claude-code",
    sourceConversationId: "conv-1",
    status: "active",
    turnCount: 8,
    artifactCount: 0,
    hasNativeMirror: true,
    nativeMirrorHydrated: true,
    nativeMirrorRedacted: false,
    lastTurnAt: "2026-12-05T10:00:00Z",
    updatedAt: "2026-12-05T10:00:00Z",
    ...overrides,
  };
}

function makeSessionSummary(
  slug: string,
  overrides: Partial<SessionSummary> = {},
): SessionSummary {
  return {
    projectFingerprint: "proj-a",
    projectName: "proj-a",
    meta: {
      schemaVersion: 2,
      id: `id-${slug}`,
      slug,
      title: `Session ${slug}`,
      sourceHarness: "claude-code",
      sourceConversationId: `conv-${slug}`,
      sourceDevice: overrides.originDeviceId ?? "jontys-mbp",
      codeCommitSha: null,
      codeBranch: "main",
      tags: [],
      createdAt: "2026-12-05T09:00:00Z",
      updatedAt: "2026-12-05T10:00:00Z",
    },
    turnCount: 12,
    artifactCount: 0,
    mergeCount: 0,
    lastTurnAt: "2026-12-05T10:00:00Z",
    sessionId: `id-${slug}`,
    originDeviceId: "jontys-mbp",
    headCount: 1,
    heads: [makeHead({ sessionId: `id-${slug}`, ownerDeviceId: overrides.originDeviceId ?? "jontys-mbp" })],
    ...overrides,
  };
}

afterEach(() => {
  __resetDemoStateForTests();
});

describe("v2.1.9 Pull Phase Separation, Progress Formatting & Popover Hero Metric", () => {
  test("cleanly separates pulling phase from uploading phase", () => {
    const pullingDaemon = makeDaemon({
      phase: "pulling",
      pullProgress: makePullProgress(),
      // Even if a stale uploadProgress object were present, pulling must take precedence
      uploadProgress: {
        remoteName: "origin",
        stage: "uploading",
        completedObjects: 1,
        totalObjects: 5,
        completedBytes: 100,
        totalBytes: 500,
        completedEvents: 1,
        totalEvents: 5,
        waveIndex: 1,
        totalWaves: 1,
        detail: null,
      },
    });
    expect(isDaemonPulling(pullingDaemon.state)).toBe(true);
    expect(isDaemonUploading(pullingDaemon.state)).toBe(false);

    const pullingByReportOnly = makeDaemon({
      phase: "idle",
      pullProgress: makePullProgress({ stage: "applying" }),
    });
    expect(isDaemonPulling(pullingByReportOnly.state)).toBe(true);
    expect(isDaemonUploading(pullingByReportOnly.state)).toBe(false);

    const uploadingDaemon = makeDaemon({
      phase: "uploading",
      pullProgress: null,
    });
    expect(isDaemonPulling(uploadingDaemon.state)).toBe(false);
    expect(isDaemonUploading(uploadingDaemon.state)).toBe(true);

    const idleDaemon = makeDaemon({ phase: "idle", pullProgress: null });
    expect(isDaemonPulling(idleDaemon.state)).toBe(false);
    expect(isDaemonUploading(idleDaemon.state)).toBe(false);
  });

  test("computePullProgressPercent prioritizes bytes, objects, then waves, and returns null when indeterminate", () => {
    expect(computePullProgressPercent(null)).toBeNull();
    expect(
      computePullProgressPercent(
        makePullProgress({
          stage: "listing",
          totalWaves: 0,
          totalObjects: 0,
          totalBytes: 0,
          downloadedBytes: 0,
        }),
      ),
    ).toBeNull();

    // Byte-weighted progress (64 MiB / 128 MiB = 50%)
    expect(computePullProgressPercent(makePullProgress())).toBe(50);

    // Falls back to objects when totalBytes is 0 (48 / 120 = 40%)
    expect(
      computePullProgressPercent(makePullProgress({ totalBytes: 0, downloadedBytes: 0 })),
    ).toBe(40);

    // Falls back to waves when totalObjects & totalBytes are 0 (3 / 10 = 30%)
    expect(
      computePullProgressPercent(
        makePullProgress({ totalBytes: 0, downloadedBytes: 0, totalObjects: 0, completedObjects: 0 }),
      ),
    ).toBe(30);
  });

  test("formats localized popover & overview pull progress summaries in zh-CN and en", () => {
    const prog = makePullProgress();

    const popZh = formatPopoverPullSummary(prog, TRANSLATIONS["zh-CN"]);
    expect(popZh).toContain("3/10");
    expect(popZh).toContain("+42");

    const popEn = formatPopoverPullSummary(prog, TRANSLATIONS.en);
    expect(popEn).toContain("3/10");
    expect(popEn).toContain("+42");

    const listingZh = formatPopoverPullSummary(
      makePullProgress({ stage: "listing", totalWaves: 0, totalObjects: 0, pulledSessions: 0 }),
      TRANSLATIONS["zh-CN"],
    );
    expect(listingZh).toBe(TRANSLATIONS["zh-CN"].popover.pullCheckingLive);

    const ovZh = formatOverviewPullStripText(prog, TRANSLATIONS["zh-CN"]);
    expect(ovZh).toContain("3/10");
    expect(ovZh).toContain("48/120");
    expect(ovZh).toContain("42");

    const ovEn = formatOverviewPullStripText(prog, TRANSLATIONS.en);
    expect(ovEn).toContain("Wave 3/10");
    expect(ovEn).toContain("48/120 objects");
    expect(ovEn).toContain("42 sessions applied");
  });

  test("resolvePopoverHeroMetric surfaces pulling tone/status, cold-pull progress, and idle cross-device hint", () => {
    const trZh = TRANSLATIONS["zh-CN"];
    const trEn = TRANSLATIONS.en;
    const prog = makePullProgress();

    // 1. Active pull with existing sessions -> tone: "pull", statusText: 拉取中 (never 上传中)
    const covExisting = computeHonestSyncCoverage({
      scopedLocallySynced: 80,
      scopedTotal: 80,
      isAllScope: true,
      hasCloudRemote: true,
      pendingUploadSessions: 0,
      pendingUploadCommits: 0,
    });
    const pullingHero = resolvePopoverHeroMetric(
      {
        syncCoverage: covExisting,
        scopedTotal: 80,
        isAllScope: true,
        isUploading: false,
        isPulling: true,
        isError: false,
        uploadProgress: null,
        pullProgress: prog,
        pendingUploadSessions: 0,
        remoteSessionsCount: 42,
        quotaSummary: null,
        quotaSubtitle: "",
      },
      trZh,
    );
    expect(pullingHero.tone).toBe("pull");
    expect(pullingHero.statusText).toBe(trZh.popover.statePulling);
    expect(pullingHero.statusText).not.toBe(trZh.popover.stateSyncing);
    expect(pullingHero.rightMeta).toContain("3/10");
    expect(pullingHero.rightMeta).toContain("+42");

    // 2. Cold pull on a fresh machine (scopedTotal === 0) -> determinate pull % (50%), tone: "pull"
    const covCold = computeHonestSyncCoverage({
      scopedLocallySynced: 0,
      scopedTotal: 0,
      isAllScope: true,
      hasCloudRemote: true,
      pendingUploadSessions: 0,
      pendingUploadCommits: 0,
    });
    const coldPullHero = resolvePopoverHeroMetric(
      {
        syncCoverage: covCold,
        scopedTotal: 0,
        isAllScope: true,
        isUploading: false,
        isPulling: true,
        isError: false,
        uploadProgress: null,
        pullProgress: prog,
        pendingUploadSessions: 0,
        quotaSummary: null,
        quotaSubtitle: "",
      },
      trEn,
    );
    expect(coldPullHero.tone).toBe("pull");
    expect(coldPullHero.percentText).toBe("50%");
    expect(coldPullHero.barPercent).toBe(50);
    expect(coldPullHero.statusText).toBe(trEn.popover.statePulling);

    // 3. Idle with remoteSessionsCount > 0 -> surfaces sleek compact cross-device hint
    const idleCrossDeviceHero = resolvePopoverHeroMetric(
      {
        syncCoverage: covExisting,
        scopedTotal: 80,
        isAllScope: true,
        isUploading: false,
        isPulling: false,
        isError: false,
        uploadProgress: null,
        pullProgress: null,
        pendingUploadSessions: 0,
        remoteSessionsCount: 5,
        quotaSummary: null,
        quotaSubtitle: "",
      },
      trZh,
    );
    expect(idleCrossDeviceHero.tone).toBe("healthy");
    expect(idleCrossDeviceHero.percentText).toBe("100%");
    expect(idleCrossDeviceHero.rightMeta).toBe(trZh.popover.remoteSessionsCompact(5));
    expect(idleCrossDeviceHero.baselineNote).toBe(trZh.popover.syncedRatio(80, 80));
  });

  test("Sidebar getDaemonIndicator reflects pulling phase with wave progress and determinate %", () => {
    const trZh = TRANSLATIONS["zh-CN"];
    const ind = getDaemonIndicator(
      makeDaemon({
        phase: "pulling",
        pullProgress: makePullProgress(),
      }),
      trZh,
    );
    expect(ind.spinning).toBe(true);
    expect(ind.text).toBe(trZh.daemon.pullingWaves(3, 10));
    expect(ind.progressPercent).toBe(50);
    expect(ind.tooltip).toContain("3/10");
    expect(ind.tooltip).toContain("42");

    const indChecking = getDaemonIndicator(
      makeDaemon({ phase: "pulling", pullProgress: null }),
      trZh,
    );
    expect(indChecking.spinning).toBe(true);
    expect(indChecking.text).toBe(trZh.daemon.pulling);
    expect(indChecking.progressPercent).toBeNull();
  });
});

describe("v2.1.9 Cross-Device Session Detection, Badges & Filtering", () => {
  test("detects remote-origin sessions, remote-head sessions, and case-insensitive local device matches", () => {
    const localSet = buildLocalDeviceSet("jontys-mbp", "Jonty's MacBook Pro");

    // 1. Remote origin device
    const fromStudio = resolveSessionDeviceOrigin(
      {
        originDeviceId: "Mac-Studio",
        heads: [{ ownerDeviceId: "Mac-Studio", deviceId: "Mac-Studio" }],
      },
      localSet,
    );
    expect(fromStudio.isCrossDevice).toBe(true);
    expect(fromStudio.isFromRemoteOrigin).toBe(true);
    expect(fromStudio.primaryRemoteDevice).toBe("Mac-Studio");
    expect(fromStudio.remoteDeviceIds).toEqual(["Mac-Studio"]);
    expect(matchesSessionDeviceFilter(fromStudio, "all")).toBe(true);
    expect(matchesSessionDeviceFilter(fromStudio, "remote")).toBe(true);
    expect(matchesSessionDeviceFilter(fromStudio, "local")).toBe(false);
    expect(formatRemoteDeviceLabel(fromStudio)).toBe("Mac-Studio");
    expect(TRANSLATIONS["zh-CN"].sessions.fromDeviceBadge(formatRemoteDeviceLabel(fromStudio))).toBe(
      "来自 Mac-Studio",
    );
    expect(TRANSLATIONS.en.sessions.fromDeviceBadge(formatRemoteDeviceLabel(fromStudio))).toBe(
      "From Mac-Studio",
    );

    // 2. Local origin with a synced remote head
    const crossDeviceHead = resolveSessionDeviceOrigin(
      {
        originDeviceId: "Jontys-MBP", // case-insensitive match with local deviceId
        heads: [
          { ownerDeviceId: "jontys-mbp", deviceId: "jontys-mbp" },
          { ownerDeviceId: "Work-MBP" },
        ],
      },
      localSet,
    );
    expect(crossDeviceHead.isCrossDevice).toBe(true);
    expect(crossDeviceHead.isFromRemoteOrigin).toBe(false);
    expect(crossDeviceHead.primaryRemoteDevice).toBe("Work-MBP");
    expect(crossDeviceHead.remoteDeviceIds).toEqual(["Work-MBP"]);
    expect(matchesSessionDeviceFilter(crossDeviceHead, "remote")).toBe(true);
    expect(matchesSessionDeviceFilter(crossDeviceHead, "local")).toBe(true);
    expect(formatRemoteDeviceLabel(crossDeviceHead)).toBe("Work-MBP");
    expect(
      TRANSLATIONS["zh-CN"].sessions.crossDeviceBadge(formatRemoteDeviceLabel(crossDeviceHead)),
    ).toBe("跨设备 · Work-MBP");
    expect(
      TRANSLATIONS.en.sessions.crossDeviceBadge(formatRemoteDeviceLabel(crossDeviceHead)),
    ).toBe("Cross-device · Work-MBP");

    // 2b. Multiple remote devices format cleanly as "<primary> +N"
    const multiRemote = resolveSessionDeviceOrigin(
      {
        originDeviceId: "Mac-Studio",
        heads: [
          { ownerDeviceId: "Mac-Studio" },
          { ownerDeviceId: "Work-MBP" },
          { ownerDeviceId: "Linux-DevBox" },
        ],
      },
      localSet,
    );
    expect(formatRemoteDeviceLabel(multiRemote)).toBe("Mac-Studio +2");

    // 3. Purely local session (matching deviceName case-insensitively)
    const pureLocal = resolveSessionDeviceOrigin(
      {
        originDeviceId: "jonty's macbook pro",
        heads: [{ ownerDeviceId: "jontys-mbp" }],
      },
      localSet,
    );
    expect(pureLocal.isCrossDevice).toBe(false);
    expect(pureLocal.isFromRemoteOrigin).toBe(false);
    expect(pureLocal.primaryRemoteDevice).toBeNull();
    expect(matchesSessionDeviceFilter(pureLocal, "local")).toBe(true);
    expect(matchesSessionDeviceFilter(pureLocal, "remote")).toBe(false);
    expect(formatRemoteDeviceLabel(pureLocal)).toBe("");

    // Distinct remote device counting across sessions
    expect(countDistinctRemoteDevices([fromStudio, crossDeviceHead, pureLocal])).toBe(2);
  });

  test("buildUnifiedSessions propagates originDeviceId and remote-head metadata onto rows", () => {
    const data: ListSessionsResult = {
      projects: [],
      sessions: [
        makeSessionSummary("remote-origin", {
          originDeviceId: "Mac-Studio",
          heads: [makeHead({ ownerDeviceId: "Mac-Studio" })],
        }),
        makeSessionSummary("local-with-remote-head", {
          originDeviceId: "jontys-mbp",
          heads: [
            makeHead({ headId: "h1", ownerDeviceId: "jontys-mbp" }),
            makeHead({ headId: "h2", ownerDeviceId: "Work-MBP" }),
          ],
        }),
        makeSessionSummary("local-only", {
          originDeviceId: "jontys-mbp",
          heads: [makeHead({ ownerDeviceId: "jontys-mbp" })],
        }),
      ],
      liveSessions: [],
      untrackedLiveSessions: [],
    };

    const rows = buildUnifiedSessions(data, "jontys-mbp", "Jonty's MacBook Pro");
    expect(rows).toHaveLength(3);

    const bySlug = new Map(rows.map((r) => [r.slug, r]));
    expect(bySlug.get("remote-origin")?.isCrossDevice).toBe(true);
    expect(bySlug.get("remote-origin")?.isFromRemoteOrigin).toBe(true);
    expect(bySlug.get("remote-origin")?.primaryRemoteDevice).toBe("Mac-Studio");

    expect(bySlug.get("local-with-remote-head")?.isCrossDevice).toBe(true);
    expect(bySlug.get("local-with-remote-head")?.isFromRemoteOrigin).toBe(false);
    expect(bySlug.get("local-with-remote-head")?.primaryRemoteDevice).toBe("Work-MBP");

    expect(bySlug.get("local-only")?.isCrossDevice).toBe(false);
    expect(bySlug.get("local-only")?.primaryRemoteDevice).toBeNull();
  });
});

describe("v2.1.9 Bidirectional Outcome Counts & Demo IPC gitPull / sync:pulled", () => {
  test("extractSyncOutcomeCounts normalizes StorageSyncResult, BidirectionalSyncResult, and daemon deltas", () => {
    expect(
      extractSyncOutcomeCounts(
        {
          pulledSessions: 5,
          pulledTurns: 48,
          pushedSessions: 2,
          pulled: true,
          pushed: true,
        },
        null,
        null,
      ),
    ).toEqual({
      pulledSessions: 5,
      pulledTurns: 48,
      pushedSessions: 2,
      anyPulled: true,
      anyPushed: true,
    });

    const prevDaemon = makeDaemon({
      pendingUploadSessions: 4,
      lastPullAt: "2026-12-05T10:00:00Z",
      lastPullSessions: 0,
    });
    const nextDaemon = makeDaemon({
      pendingUploadSessions: 0,
      lastPullAt: "2026-12-05T10:05:00Z",
      lastPullSessions: 3,
      lastPullTurns: 19,
    });
    expect(
      extractSyncOutcomeCounts(
        {
          snapshotsIndexed: 3,
          turnsIndexed: 19,
          pulled: true,
          pushed: true,
        },
        prevDaemon,
        nextDaemon,
      ),
    ).toEqual({
      pulledSessions: 3,
      pulledTurns: 19,
      pushedSessions: 4,
      anyPulled: true,
      anyPushed: true,
    });

    // Fallback to snapshotsIndexed when daemon lastPullAt didn't advance
    expect(
      extractSyncOutcomeCounts(
        {
          snapshotsIndexed: 2,
          turnsIndexed: 11,
          pulled: true,
          pushed: false,
        },
        null,
        null,
      ),
    ).toEqual({
      pulledSessions: 2,
      pulledTurns: 11,
      pushedSessions: 0,
      anyPulled: true,
      anyPushed: false,
    });
  });

  test("demo IPC gitPull emits pulling progress + sync:pulled, adds remote session once, then reports up-to-date", async () => {
    const phases: string[] = [];
    const pulledEvents: SyncPulledEvent[] = [];
    let sawPullProgress = false;

    const unlistenDaemon = await subscribeEvent("daemon:state-changed", (ev) => {
      if (ev.state?.phase) phases.push(ev.state.phase);
      if (ev.state?.pullProgress) sawPullProgress = true;
    });
    const unlistenPulled = await subscribeEvent("sync:pulled", (ev) => {
      pulledEvents.push(ev);
    });

    try {
      const before = await humaApi.listSessions();
      const beforeCount = before.sessions.length;

      const first = await humaApi.gitPull({ remoteName: "origin", autoMerge: true });
      expect(first.pulled).toBe(true);
      expect(first.pulledSessions).toBe(1);
      expect(first.pulledTurns).toBe(14);
      expect(phases).toContain("pulling");
      expect(phases[phases.length - 1]).toBe("idle");
      expect(sawPullProgress).toBe(true);
      expect(pulledEvents.length).toBeGreaterThanOrEqual(1);
      expect(pulledEvents[0].remoteName).toBe("origin");
      expect(pulledEvents[0].pulledSessions).toBe(1);

      const after = await humaApi.listSessions();
      expect(after.sessions.length).toBe(beforeCount + 1);
      const pulledRow = after.sessions.find((s) => s.meta.slug === "claude-mac-studio-wave-pull");
      expect(pulledRow?.originDeviceId).toBe("Mac-Studio");

      const daemonAfter = await humaApi.getDaemonStatus();
      expect(daemonAfter.state?.phase).toBe("idle");
      expect(daemonAfter.state?.pullProgress).toBeNull();
      expect(daemonAfter.state?.lastPullAt).toBeTruthy();
      expect(daemonAfter.state?.remoteSessionsCount ?? 0).toBeGreaterThanOrEqual(3);

      // Repeat pull -> already up-to-date
      const second = await humaApi.gitPull({ remoteName: "origin", autoMerge: true });
      expect(second.pulled).toBe(false);
      expect(second.pulledSessions).toBe(0);
    } finally {
      unlistenDaemon();
      unlistenPulled();
    }
  });
});

describe("v2.1.9 RemotesView Inline Edit & Google Drive Edit Save Plan (#59)", () => {
  function makeGdriveRcloneRemote(overrides: Partial<ConfiguredRemote> = {}): ConfiguredRemote {
    return {
      name: "gdrive",
      kind: "rclone",
      providerHint: "gdrive",
      url: "rclone://huma-gdrive/HumaSync",
      isDefault: true,
      hasStoredCredentials: true,
      hasEncryptionPassphrase: false,
      hydrationMode: "on-demand",
      encTier: "none",
      quota: { preset: "gdrive-free", maxBytes: 15_032_385_536, warnPercent: 80 },
      updatedAt: "2026-12-05T08:00:00Z",
      ...overrides,
    };
  }

  test("editing an existing rclone://huma-gdrive remote saves via upsert_remote preserving rclone kind without browser OAuth", () => {
    const remote = makeGdriveRcloneRemote();
    const form = wizardFromRemote(remote);

    expect(form.mode).toBe("edit");
    expect(form.provider).toBe("gdrive");
    expect(form.gdriveFolder).toBe("HumaSync");
    expect(form.gdriveAppData).toBe(false);
    expect(form.gdriveRelogin).toBe(false);
    expect(form.originalRemoteKind).toBe("rclone");
    expect(form.originalRcloneRemoteName).toBe("huma-gdrive");

    // Default save in edit mode -> direct upsert_remote preserving rclone://huma-gdrive/HumaSync
    const planUnchanged = resolveRemoteSavePlan(form);
    expect(planUnchanged).toEqual({
      action: "upsert_remote",
      provider: "rclone",
      url: "rclone://huma-gdrive/HumaSync",
    });

    // Editing folder / hydration / E2EE -> still direct upsert_remote with updated subpath
    const planFolderUpdated = resolveRemoteSavePlan({
      ...form,
      gdriveFolder: "TeamSessions",
      hydrationMode: "eager",
      passphrase: "secret-passphrase",
    });
    expect(planFolderUpdated).toEqual({
      action: "upsert_remote",
      provider: "rclone",
      url: "rclone://huma-gdrive/TeamSessions",
    });

    // Explicitly checking gdriveRelogin -> runs browser OAuth re-authorization
    const planRelogin = resolveRemoteSavePlan({ ...form, gdriveRelogin: true });
    expect(planRelogin).toEqual({
      action: "mount_google_drive_oauth",
      provider: "gdrive",
      url: "gdrive://HumaSync",
    });
  });

  test("editing custom-named rclone Google Drive or native gdrive:// remotes preserves exact kind & URL", () => {
    const customRclone = makeGdriveRcloneRemote({
      name: "work-drive",
      url: "rclone://huma-gdrive-work/Engineering/Logs",
    });
    const customForm = wizardFromRemote(customRclone);
    expect(customForm.gdriveFolder).toBe("Engineering/Logs");
    expect(customForm.originalRcloneRemoteName).toBe("huma-gdrive-work");
    expect(resolveRemoteSavePlan(customForm)).toEqual({
      action: "upsert_remote",
      provider: "rclone",
      url: "rclone://huma-gdrive-work/Engineering/Logs",
    });

    const nativeGdrive = makeGdriveRcloneRemote({
      kind: "gdrive",
      url: "gdrive://HumaSync",
    });
    const nativeForm = wizardFromRemote(nativeGdrive);
    expect(resolveRemoteSavePlan(nativeForm)).toEqual({
      action: "upsert_remote",
      provider: "gdrive",
      url: "gdrive://HumaSync",
    });

    // Adding a new Google Drive remote still triggers browser OAuth flow
    const addForm = { ...emptyWizard(), mode: "add" as const, provider: "gdrive" as const };
    expect(resolveRemoteSavePlan(addForm)).toEqual({
      action: "mount_google_drive_oauth",
      provider: "gdrive",
      url: "gdrive://HumaSync",
    });
  });

  test("UI source & CSS contracts enforce inline Remotes edit, explicit Pull button, sync:pulled wiring, and Popover/CSS invariants", () => {
    const remotesSrc = readFileSync(resolve(SRC_ROOT, "views/RemotesView.tsx"), "utf8");
    const appSrc = readFileSync(resolve(SRC_ROOT, "App.tsx"), "utf8");
    const popoverSrc = readFileSync(resolve(SRC_ROOT, "popover/TrayPopoverApp.tsx"), "utf8");
    const overviewSrc = readFileSync(resolve(SRC_ROOT, "views/OverviewView.tsx"), "utf8");
    const sessionsSrc = readFileSync(resolve(SRC_ROOT, "views/SessionsView.tsx"), "utf8");
    const popoverCss = readFileSync(resolve(SRC_ROOT, "styles/popover.css"), "utf8");
    const appCss = readFileSync(resolve(SRC_ROOT, "styles/app.css"), "utf8");

    // 1. RemotesView inline edit drawer renders inside `.remote-entry` without `.provider-card-grid`
    expect(remotesSrc).toContain("remote-edit-drawer");
    expect(remotesSrc).toContain("tr.remotes.inlineEditHeading");
    expect(remotesSrc).toContain("tr.remotes.wizardSaveEdit");
    expect(remotesSrc).toContain("tr.remotes.gdriveReloginInlineCheck");
    expect(remotesSrc).toContain("tr.remotes.gdriveReauthSave");
    expect(remotesSrc).toContain("handlePullThis");
    expect(remotesSrc).toContain("tr.remotes.pullThis");
    const drawerStart = remotesSrc.indexOf('<form className="remote-edit-drawer"');
    const drawerEnd = remotesSrc.indexOf("</form>", drawerStart);
    expect(drawerStart).toBeGreaterThan(-1);
    expect(remotesSrc.slice(drawerStart, drawerEnd)).not.toContain("provider-card-grid");

    // 2. Live sync:pulled wave refresh in App.tsx and TrayPopoverApp.tsx
    expect(appSrc).toContain('subscribeEvent("sync:pulled"');
    expect(popoverSrc).toContain('subscribeEvent("sync:pulled"');

    // 3. OverviewView bidirectional summary + clickable jump to remote sessions
    expect(overviewSrc).toContain("ov-pull-strip");
    expect(overviewSrc).toContain("ov-remote-sessions-link");
    expect(overviewSrc).toContain("onOpenRemoteSessions");

    // 4. SessionsView device filter + remote badge
    expect(sessionsSrc).toContain("sessions-device-filter");
    expect(sessionsSrc).toContain("pill-remote-device");

    // 5. Popover CSS keeps exact 368x452 docked shell & defines pull accent tokens in light, explicit dark, AND system dark
    expect(popoverCss).toContain("--pop-pull: #2563eb;");
    expect((popoverCss.match(/--pop-pull:\s*#38bdf8;/g) ?? []).length).toBe(2);
    expect(popoverCss).toContain(".pop-progress-fill.tone-pull");
    expect(popoverCss).toContain(".pop-live-dot.pull");
    expect(popoverCss).toContain("height: min(452px, calc(100vh - 16px));");

    // 5b. app.css also defines --pop-pull in light, explicit dark, AND system dark
    expect(appCss).toContain("--pop-pull: #2563eb;");
    expect((appCss.match(/--pop-pull:\s*#38bdf8;/g) ?? []).length).toBe(2);

    // 5c. Minimalist 2-section Popover (#64): removes redundant histogram/3-KPIs/right card while Overview keeps ActivityHistogram
    expect(popoverSrc).toContain("pop-sync-card");
    expect(popoverSrc).toContain("pop-sync-lanes");
    expect(popoverSrc).toContain("pop-heatmap-card");
    expect(popoverSrc).toContain("ActivityHeatmap");
    expect(popoverSrc).not.toContain("ActivityHistogram");
    expect(popoverSrc).not.toContain("pop-kpi-strip");
    expect(popoverSrc).not.toContain("pop-remote-card");
    expect(overviewSrc).toContain("ActivityHistogram");

    // 6. app.css maintains strictly 1 overflow-x: auto (diff-pre only)
    const overflowAutoMatches = appCss.match(/overflow-x:\s*auto/g) ?? [];
    expect(overflowAutoMatches.length).toBe(1);
  });

  test("Minimalist Popover Upload & Download lane formatters stay concise without redundant text (#64)", () => {
    const trZh = TRANSLATIONS["zh-CN"];
    const trEn = TRANSLATIONS.en;

    const covSynced = computeHonestSyncCoverage({
      scopedTotal: 813,
      scopedLocallySynced: 813,
      isAllScope: true,
      hasCloudRemote: true,
      pendingUploadCommits: 0,
      pendingUploadSessions: 0,
    });
    expect(
      formatPopoverUploadLaneText(
        {
          syncCoverage: covSynced,
          scopedTotal: 813,
          isAllScope: true,
          hasCloudRemote: true,
          isUploading: false,
          uploadProgress: null,
          pendingUploadSessions: 0,
        },
        trZh,
      ),
    ).toBe("已上传 813/813");
    expect(
      formatPopoverUploadLaneText(
        {
          syncCoverage: covSynced,
          scopedTotal: 813,
          isAllScope: true,
          hasCloudRemote: true,
          isUploading: false,
          uploadProgress: null,
          pendingUploadSessions: 0,
        },
        trEn,
      ),
    ).toBe("Uploaded 813/813");

    // Active upload with waves & bytes
    const covPending = computeHonestSyncCoverage({
      scopedTotal: 813,
      scopedLocallySynced: 813,
      isAllScope: true,
      hasCloudRemote: true,
      pendingUploadCommits: 24,
      pendingUploadSessions: 12,
    });
    const uploadingZh = formatPopoverUploadLaneText(
      {
        syncCoverage: covPending,
        scopedTotal: 813,
        isAllScope: true,
        hasCloudRemote: true,
        isUploading: true,
        uploadProgress: {
          completedObjects: 112,
          totalObjects: 160,
          completedBytes: 44_900_000,
          totalBytes: 66_500_000,
          waveIndex: 5,
          totalWaves: 6,
        },
        pendingUploadSessions: 12,
      },
      trZh,
    );
    expect(uploadingZh).toContain("5/6");
    expect(uploadingZh).toContain("MB");

    // Local-only mode
    const covLocal = computeHonestSyncCoverage({
      scopedTotal: 12,
      scopedLocallySynced: 12,
      isAllScope: true,
      hasCloudRemote: false,
      pendingUploadCommits: 0,
      pendingUploadSessions: 0,
    });
    expect(
      formatPopoverUploadLaneText(
        {
          syncCoverage: covLocal,
          scopedTotal: 12,
          isAllScope: true,
          hasCloudRemote: false,
          isUploading: false,
          uploadProgress: null,
          pendingUploadSessions: 0,
        },
        trZh,
      ),
    ).toBe("已记录 12/12");

    // Download / Pull lane: live pulling, idle with remote sessions, idle up-to-date
    expect(
      formatPopoverPullLaneText(
        { isPulling: true, pullProgress: makePullProgress(), remoteSessionsCount: 42 },
        trZh,
      ),
    ).toBe("波次 3/10 · 已拉取 42 会话");
    expect(
      formatPopoverPullLaneText(
        { isPulling: true, pullProgress: makePullProgress(), remoteSessionsCount: 42 },
        trEn,
      ),
    ).toBe("Wave 3/10 · +42 sessions");
    expect(
      formatPopoverPullLaneText(
        { isPulling: false, pullProgress: null, remoteSessionsCount: 619 },
        trZh,
      ),
    ).toBe("来自其他设备 619 会话");
    expect(
      formatPopoverPullLaneText(
        { isPulling: false, pullProgress: null, remoteSessionsCount: 619 },
        trEn,
      ),
    ).toBe("619 from other devices");
    expect(
      formatPopoverPullLaneText(
        { isPulling: false, pullProgress: null, remoteSessionsCount: 0 },
        trZh,
      ),
    ).toBe("云端已是最新");
    expect(
      formatPopoverPullLaneText(
        { isPulling: false, pullProgress: null, remoteSessionsCount: 0 },
        trEn,
      ),
    ).toBe("Cloud up to date");
  });
});
