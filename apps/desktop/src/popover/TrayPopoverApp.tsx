import { type WheelEvent, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { AgentIcon } from "../components/AgentIcon.tsx";
import {
  HumaBirdMark,
  IconAlert,
  IconBranch,
  IconChevronLeft,
  IconChevronUp,
  IconCloudflare,
  IconEnterpriseServer,
  IconGoogleDrive,
  IconLocalFolderColor,
  IconOssCloud,
  IconPin,
  IconRclone,
  IconS3Bucket,
  IconSettings,
  IconSync,
  IconWebDavNas,
} from "../components/Icons.tsx";
import { formatCompactCount, type HeatmapMode } from "../lib/activity.ts";
import { filterConnectedAgents, filterDetectedAgents } from "../lib/agent-icons-data.ts";
import { getHarnessMeta, getTranslations } from "../lib/i18n.ts";
import { formatIpcError, humaApi, isTauriRuntime, stripAnsi, subscribeEvent } from "../lib/ipc.ts";
import {
  computeHonestSyncCoverage,
  formatQuotaBytes,
  getQuotaMeterSummary,
  invalidateCachedRemoteQuota,
  isQuotaSupportedRemote,
  resolveOverviewQuotaDisplay,
  resolvePopoverHeroMetric,
  setCachedRemoteQuota,
  type OverviewProviderIconKind,
} from "../lib/quota-helpers.ts";
import {
  hidePopover,
  openMainWindow,
  quitApp,
  readInitialTheme,
  THEME_STORAGE_KEY,
} from "../lib/tauri.ts";
import type {
  ActivityHeatmapDay,
  ActivityHeatmapReport,
  AppBootstrap,
  ConfiguredRemote,
  DaemonStatusReport,
  DesktopUpdateState,
  DetectedHarnessInfo,
  HarnessType,
  HumaConfig,
  ListSessionsResult,
  Locale,
  RemoteQuotaReport,
  ThemePreference,
} from "../lib/types.ts";
import { buildUnifiedSessions, type UnifiedSessionRow } from "../views/SessionsView.tsx";
import { ActivityHeatmap } from "./ActivityHeatmap.tsx";
import { ActivityHistogram } from "./ActivityHistogram.tsx";
import { ConcaveShell } from "./ConcaveShell.tsx";

const HEATMAP_WINDOW_DAYS = 182;
const STATIC_CACHE_TTL_MS = 30_000;

function renderPopoverProviderIcon(icon: OverviewProviderIconKind, size = 16) {
  switch (icon) {
    case "gdrive":
      return <IconGoogleDrive size={size} />;
    case "r2":
      return <IconCloudflare size={size + 1} />;
    case "s3":
      return <IconS3Bucket size={size} />;
    case "oss":
      return <IconOssCloud size={size} />;
    case "webdav":
      return <IconWebDavNas size={size} />;
    case "enterprise":
      return <IconEnterpriseServer size={size} />;
    case "local":
      return <IconLocalFolderColor size={size} />;
    case "rclone":
      return <IconRclone size={size} />;
    case "git":
      return <IconBranch size={size} />;
  }
}

function readPreviewQueryOverride(key: string): string | null {
  if (typeof window === "undefined" || isTauriRuntime()) return null;
  try {
    return new URLSearchParams(window.location.search).get(key);
  } catch {
    return null;
  }
}

function detectInitialMacPlatform(): boolean {
  const override = readPreviewQueryOverride("platform");
  if (override === "macos") return true;
  if (override === "windows" || override === "linux") return false;
  if (typeof navigator === "undefined") return true;
  return /Mac|Darwin/i.test(navigator.platform || navigator.userAgent);
}

function formatLocalHourMinute(ts: Date): string {
  const hh = String(ts.getHours()).padStart(2, "0");
  const mm = String(ts.getMinutes()).padStart(2, "0");
  return `${hh}:${mm}`;
}

function toLocalYmd(date: Date): string {
  const y = date.getFullYear();
  const m = String(date.getMonth() + 1).padStart(2, "0");
  const d = String(date.getDate()).padStart(2, "0");
  return `${y}-${m}-${d}`;
}

/**
 * Fallback heatmap synthesizer when `get_activity_heatmap` is temporarily unavailable.
 * Derives per-day session & turn totals directly from loaded local sessions.
 */
function synthesizeFallbackHeatmap(
  sessions: ReadonlyArray<UnifiedSessionRow>,
  harness: HarnessType | "all",
): ActivityHeatmapReport {
  const scoped = harness === "all" ? sessions : sessions.filter((s) => s.harness === harness);
  const byDate = new Map<string, ActivityHeatmapDay>();
  const now = new Date();
  const todayKey = toLocalYmd(now);

  for (const s of scoped) {
    const parsed = typeof s.updatedAtMs === "number" ? s.updatedAtMs : Date.parse(s.updatedAt);
    if (!parsed || Number.isNaN(parsed)) continue;
    const key = toLocalYmd(new Date(parsed));
    const existing = byDate.get(key) ?? { date: key, sessions: 0, turns: 0, bytes: 0 };
    existing.sessions += 1;
    existing.turns += Math.max(0, s.turnsCount || 0);
    byDate.set(key, existing);
  }

  const days: ActivityHeatmapDay[] = [];
  for (let offset = HEATMAP_WINDOW_DAYS - 1; offset >= 0; offset -= 1) {
    const dt = new Date(now.getFullYear(), now.getMonth(), now.getDate() - offset, 12, 0, 0, 0);
    const key = toLocalYmd(dt);
    days.push(byDate.get(key) ?? { date: key, sessions: 0, turns: 0, bytes: 0 });
  }

  const todayEntry = byDate.get(todayKey);
  const last30 = days.slice(-30);
  let last30dSessions = 0;
  let last30dTurns = 0;
  let activeDays30d = 0;
  for (const d of last30) {
    last30dSessions += d.sessions;
    last30dTurns += d.turns;
    if (d.turns > 0 || d.sessions > 0) activeDays30d += 1;
  }

  let totalSessions = 0;
  let totalTurns = 0;
  let peakDailyTurns = 0;
  for (const s of scoped) {
    totalSessions += 1;
    totalTurns += Math.max(0, s.turnsCount || 0);
  }
  for (const d of days) {
    if (d.turns > peakDailyTurns) peakDailyTurns = d.turns;
  }

  return {
    harness: harness === "all" ? null : harness,
    days,
    todaySessions: todayEntry?.sessions ?? 0,
    todayTurns: todayEntry?.turns ?? 0,
    last30dSessions,
    last30dTurns,
    totalSessions,
    totalTurns,
    activeDays30d,
    peakDailyTurns,
  };
}

export function TrayPopoverApp() {
  const [theme, setTheme] = useState<ThemePreference>(readInitialTheme);
  const [locale, setLocale] = useState<Locale>(() => {
    const override = readPreviewQueryOverride("lang");
    return override === "zh-CN" || override === "en" ? override : "en";
  });
  const [bootstrap, setBootstrap] = useState<AppBootstrap | null>(null);
  const [config, setConfig] = useState<HumaConfig | null>(null);
  const [harnesses, setHarnesses] = useState<DetectedHarnessInfo[]>([]);
  const [daemon, setDaemon] = useState<DaemonStatusReport | null>(null);
  const [sessionsData, setSessionsData] = useState<ListSessionsResult | null>(null);
  const [remotes, setRemotes] = useState<ConfiguredRemote[]>([]);
  const [quotaReport, setQuotaReport] = useState<RemoteQuotaReport | null>(null);
  const [heatmapReport, setHeatmapReport] = useState<ActivityHeatmapReport | null>(null);
  const [updateState, setUpdateState] = useState<DesktopUpdateState | null>(null);

  const [selectedHarness, setSelectedHarness] = useState<HarnessType | "all">("all");
  const [heatmapMode, setHeatmapMode] = useState<HeatmapMode>("daily");
  const [pinned, setPinned] = useState(false);
  const [syncing, setSyncing] = useState(false);
  const [lastUpdatedAt, setLastUpdatedAt] = useState<Date>(() => new Date());
  const [ipcError, setIpcError] = useState<string | null>(null);
  const [stripFade, setStripFade] = useState<{ left: boolean; right: boolean }>({
    left: false,
    right: false,
  });

  const loadSeqRef = useRef(0);
  const heatmapSeqRef = useRef(0);
  const heatmapCacheRef = useRef<Map<string, ActivityHeatmapReport>>(new Map());
  const bootstrapCacheRef = useRef<{ value: AppBootstrap; fetchedAt: number } | null>(null);
  const harnessesCacheRef = useRef<{ value: DetectedHarnessInfo[]; fetchedAt: number } | null>(
    null,
  );
  const selectedHarnessRef = useRef<HarnessType | "all">("all");
  const remotesRef = useRef<ConfiguredRemote[]>([]);
  const defaultRemoteNameRef = useRef<string | null>(null);
  const prevLastUploadAtRef = useRef<string | null | undefined>(undefined);
  const pillStripRef = useRef<HTMLDivElement | null>(null);

  selectedHarnessRef.current = selectedHarness;
  remotesRef.current = remotes;
  defaultRemoteNameRef.current = config?.defaultRemote ?? null;
  const tr = useMemo(() => getTranslations(locale), [locale]);

  const isMacDocked = useMemo(() => {
    const override = readPreviewQueryOverride("platform");
    if (override === "macos") return true;
    if (override === "windows" || override === "linux") return false;
    if (bootstrap) return bootstrap.platform === "macos";
    return detectInitialMacPlatform();
  }, [bootstrap]);

  // Sync theme & lang attributes on documentElement + native macOS NSVisualEffectView appearance
  useEffect(() => {
    document.documentElement.dataset.theme = theme;
    void humaApi.setPopoverAppearance(theme).catch(() => {});
  }, [theme]);

  useEffect(() => {
    document.documentElement.lang = locale;
  }, [locale]);

  useEffect(() => {
    const onStorage = (ev: StorageEvent) => {
      if (ev.key === THEME_STORAGE_KEY) {
        setTheme(readInitialTheme());
      }
    };
    window.addEventListener("storage", onStorage);
    return () => window.removeEventListener("storage", onStorage);
  }, []);

  const refreshQuotaAsync = useCallback(
    async (
      remoteList: ConfiguredRemote[],
      defaultName?: string | null,
      options?: { forceRefresh?: boolean },
    ) => {
      const target =
        remoteList.find((r) => r.isDefault) ??
        (defaultName ? remoteList.find((r) => r.name === defaultName) : undefined) ??
        remoteList[0] ??
        null;
      if (!target || !isQuotaSupportedRemote(target)) {
        setQuotaReport(null);
        return;
      }
      try {
        const rep = await humaApi.getRemoteQuota(target.name, {
          forceRefresh: Boolean(options?.forceRefresh),
        });
        setCachedRemoteQuota(target.name, rep);
        setQuotaReport(rep.supported ? rep : null);
      } catch {
        // Non-fatal; popover keeps existing quota visible without flicker
      }
    },
    [],
  );

  const fetchHeatmap = useCallback(async (harness: HarnessType | "all") => {
    const seq = ++heatmapSeqRef.current;
    try {
      const report = await humaApi.getActivityHeatmap({
        harness: harness === "all" ? null : harness,
        days: HEATMAP_WINDOW_DAYS,
      });
      heatmapCacheRef.current.set(harness, report);
      if (heatmapSeqRef.current === seq) {
        setHeatmapReport(report);
      }
    } catch {
      if (heatmapSeqRef.current === seq && !heatmapCacheRef.current.has(harness)) {
        setHeatmapReport(null);
      }
    }
  }, []);

  const loadPopoverData = useCallback(
    async (options?: { forceFull?: boolean }) => {
      const seq = ++loadSeqRef.current;
      const now = Date.now();
      const forceFull = Boolean(options?.forceFull);
      const cachedBootstrap = bootstrapCacheRef.current;
      const bootstrapFresh =
        !forceFull &&
        cachedBootstrap !== null &&
        cachedBootstrap.value.onboardingCompleted &&
        cachedBootstrap.value.initialized &&
        now - cachedBootstrap.fetchedAt < STATIC_CACHE_TTL_MS;

      try {
        if (bootstrapFresh) {
          const activeHarness = selectedHarnessRef.current;
          const cachedHarnesses = harnessesCacheRef.current;
          const harnessesFresh =
            cachedHarnesses !== null && now - cachedHarnesses.fetchedAt < STATIC_CACHE_TTL_MS;

          const dynamicTasks: Promise<unknown>[] = [
            humaApi
              .getDaemonStatus()
              .then((dae) => {
                if (loadSeqRef.current === seq) setDaemon(dae);
              })
              .catch(() => {}),
            humaApi
              .listSessions({ includeLive: false })
              .then((sess) => {
                if (loadSeqRef.current === seq) setSessionsData(sess);
              })
              .catch(() => {}),
            fetchHeatmap(activeHarness),
          ];

          if (!harnessesFresh) {
            dynamicTasks.push(
              humaApi
                .detectHarnesses()
                .then((har) => {
                  harnessesCacheRef.current = { value: har.harnesses, fetchedAt: Date.now() };
                  if (loadSeqRef.current === seq) setHarnesses(har.harnesses);
                })
                .catch(() => {}),
            );
          }

          await Promise.allSettled(dynamicTasks);
          if (loadSeqRef.current === seq) {
            setIpcError(null);
            setLastUpdatedAt(new Date());
          }
          return;
        }

        const boot = await humaApi.getAppBootstrap();
        if (loadSeqRef.current !== seq) return;
        bootstrapCacheRef.current = { value: boot, fetchedAt: Date.now() };
        setBootstrap(boot);
        const langOverride = readPreviewQueryOverride("lang");
        setLocale(
          langOverride === "zh-CN" || langOverride === "en" ? langOverride : boot.locale,
        );
        setIpcError(null);

        if (!boot.onboardingCompleted || !boot.initialized) {
          await Promise.allSettled([
            humaApi
              .getDaemonStatus()
              .then((dae) => {
                if (loadSeqRef.current === seq) setDaemon(dae);
              })
              .catch(() => {}),
            humaApi
              .updateGetState()
              .then((upd) => {
                if (loadSeqRef.current === seq) setUpdateState(upd);
              })
              .catch(() => {}),
          ]);
          if (loadSeqRef.current === seq) setLastUpdatedAt(new Date());
          return;
        }

        const activeHarness = selectedHarnessRef.current;

        // Progressive sub-20ms pure-Rust reads (`includeLive: false` — never blocks popover open)
        await Promise.allSettled([
          humaApi
            .getConfig()
            .then((cfg) => {
              if (loadSeqRef.current === seq) setConfig(cfg);
            })
            .catch(() => {}),
          humaApi
            .detectHarnesses()
            .then((har) => {
              harnessesCacheRef.current = { value: har.harnesses, fetchedAt: Date.now() };
              if (loadSeqRef.current === seq) setHarnesses(har.harnesses);
            })
            .catch(() => {}),
          humaApi
            .getDaemonStatus()
            .then((dae) => {
              if (loadSeqRef.current === seq) setDaemon(dae);
            })
            .catch(() => {}),
          humaApi
            .listSessions({ includeLive: false })
            .then((sess) => {
              if (loadSeqRef.current === seq) setSessionsData(sess);
            })
            .catch(() => {}),
          humaApi
            .listRemotes()
            .then((rem) => {
              if (loadSeqRef.current !== seq) return;
              setRemotes(rem.remotes);
              void refreshQuotaAsync(rem.remotes, rem.defaultRemote);
            })
            .catch(() => {}),
          humaApi
            .updateGetState()
            .then((upd) => {
              if (loadSeqRef.current === seq) setUpdateState(upd);
            })
            .catch(() => {}),
          fetchHeatmap(activeHarness),
        ]);

        if (loadSeqRef.current === seq) {
          setLastUpdatedAt(new Date());
        }
      } catch (err) {
        if (loadSeqRef.current === seq) {
          setIpcError(formatIpcError(err));
        }
      }
    },
    [fetchHeatmap, refreshQuotaAsync],
  );

  useEffect(() => {
    void loadPopoverData();
  }, [loadPopoverData]);

  // Instant 0ms stale-while-revalidate switch when switching agent filter pills
  const handleSelectHarness = useCallback(
    (next: HarnessType | "all") => {
      if (next === selectedHarnessRef.current) return;
      setSelectedHarness(next);
      const cached = heatmapCacheRef.current.get(next);
      if (cached) {
        setHeatmapReport(cached);
      }
      void fetchHeatmap(next);
    },
    [fetchHeatmap],
  );

  // Subscribe to Tauri push events
  useEffect(() => {
    let active = true;
    const unlisteners: Array<() => void> = [];

    const setup = async () => {
      const subs = await Promise.all([
        subscribeEvent("popover:shown", () => {
          if (!active) return;
          setTheme(readInitialTheme());
          void loadPopoverData();
        }),
        subscribeEvent("harnesses:changed", () => {
          if (!active) return;
          harnessesCacheRef.current = null;
          void humaApi
            .detectHarnesses()
            .then((res) => {
              if (active) {
                harnessesCacheRef.current = { value: res.harnesses, fetchedAt: Date.now() };
                setHarnesses(res.harnesses);
              }
            })
            .catch(() => {});
        }),
        subscribeEvent("daemon:state-changed", (payload) => {
          if (active) {
            setDaemon(payload);
            setLastUpdatedAt(new Date());
          }
        }),
        subscribeEvent("update:state-changed", (payload) => {
          if (active) setUpdateState(payload);
        }),
        subscribeEvent("git:operation-status", (payload) => {
          if (active && payload.op === "sync") {
            setSyncing(payload.running);
          }
        }),
        subscribeEvent("quota:invalidated", (payload) => {
          if (!active) return;
          invalidateCachedRemoteQuota(payload?.remoteName ?? undefined);
          if (remotesRef.current.length > 0) {
            void refreshQuotaAsync(remotesRef.current, defaultRemoteNameRef.current, {
              forceRefresh: true,
            });
          }
        }),
      ]);
      if (!active) {
        for (const u of subs) u();
      } else {
        unlisteners.push(...subs);
      }
    };

    void setup();
    return () => {
      active = false;
      for (const u of unlisteners) u();
    };
  }, [loadPopoverData, refreshQuotaAsync]);

  // Also refresh cached quota whenever `daemon.state.lastUploadAt` advances after mount
  useEffect(() => {
    const nextUploadAt = daemon?.state?.lastUploadAt ?? null;
    if (prevLastUploadAtRef.current === undefined) {
      prevLastUploadAtRef.current = nextUploadAt;
      return;
    }
    if (nextUploadAt && nextUploadAt !== prevLastUploadAtRef.current) {
      prevLastUploadAtRef.current = nextUploadAt;
      invalidateCachedRemoteQuota();
      if (remotesRef.current.length > 0) {
        void refreshQuotaAsync(remotesRef.current, defaultRemoteNameRef.current, {
          forceRefresh: true,
        });
      }
    }
  }, [daemon?.state?.lastUploadAt, refreshQuotaAsync]);

  // Esc collapses popover cleanly
  useEffect(() => {
    const onKeyDown = (ev: KeyboardEvent) => {
      if (ev.key === "Escape") {
        ev.preventDefault();
        void hidePopover();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, []);

  // Derived sessions & agent filter list
  const unifiedSessions = useMemo(
    () => buildUnifiedSessions(sessionsData),
    [sessionsData],
  );

  const sessionCountsByHarness = useMemo(() => {
    const map: Record<string, number> = {};
    for (const s of unifiedSessions) {
      map[s.harness] = (map[s.harness] ?? 0) + 1;
    }
    return map;
  }, [unifiedSessions]);

  const filterAgents = useMemo(() => {
    const connected = filterConnectedAgents(harnesses, sessionCountsByHarness);
    const pool =
      connected.length > 0 ? connected : filterDetectedAgents(harnesses, sessionCountsByHarness);
    return [...pool].sort(
      (a, b) =>
        (sessionCountsByHarness[b.harness] ?? 0) - (sessionCountsByHarness[a.harness] ?? 0),
    );
  }, [harnesses, sessionCountsByHarness]);

  // Reset selectedHarness back to "all" if disconnected & removed from pool
  useEffect(() => {
    if (
      selectedHarness !== "all" &&
      filterAgents.length > 0 &&
      !filterAgents.some((agent) => agent.harness === selectedHarness)
    ) {
      setSelectedHarness("all");
      const cachedAll = heatmapCacheRef.current.get("all");
      if (cachedAll) {
        setHeatmapReport(cachedAll);
      }
      void fetchHeatmap("all");
    }
  }, [selectedHarness, filterAgents, fetchHeatmap]);

  const effectiveHeatmap = useMemo(() => {
    if (
      heatmapReport &&
      (heatmapReport.harness ?? "all") === (selectedHarness === "all" ? "all" : selectedHarness)
    ) {
      return heatmapReport;
    }
    const cached = heatmapCacheRef.current.get(selectedHarness);
    if (cached) {
      return cached;
    }
    return synthesizeFallbackHeatmap(unifiedSessions, selectedHarness);
  }, [heatmapReport, unifiedSessions, selectedHarness]);

  // Cloud Remote & Quota derivation
  const defaultRemote =
    remotes.find((r) => r.isDefault) ??
    (config?.defaultRemote ? remotes.find((r) => r.name === config.defaultRemote) : undefined) ??
    remotes[0] ??
    null;

  const quotaSummary =
    defaultRemote &&
    quotaReport &&
    quotaReport.supported &&
    quotaReport.remoteName === defaultRemote.name
      ? getQuotaMeterSummary(quotaReport)
      : null;

  const quotaDisplay = resolveOverviewQuotaDisplay(defaultRemote, quotaReport, quotaSummary, tr);

  // Daemon & upload state derivation
  const isRunning = Boolean(daemon?.running);
  const isPaused = Boolean(daemon?.state?.paused || daemon?.state?.phase === "paused");
  const cleanDaemonError = daemon?.state?.lastError
    ? stripAnsi(daemon.state.lastError).trim()
    : "";
  const isError = Boolean(daemon?.state?.phase === "error" || cleanDaemonError);
  const uploadProgress = daemon?.state?.uploadProgress ?? null;
  const isUploading =
    syncing ||
    daemon?.state?.phase === "uploading" ||
    daemon?.state?.phase === "snapshotting" ||
    Boolean(uploadProgress && uploadProgress.totalObjects > 0);
  const pendingUploadCommits = daemon?.state?.pendingUploadCommits ?? 0;
  const pendingUploadSessions = daemon?.state?.pendingUploadSessions ?? 0;

  // Hero sync coverage / cloud storage calculation
  const scopedSessions = useMemo(
    () =>
      selectedHarness === "all"
        ? unifiedSessions
        : unifiedSessions.filter((s) => s.harness === selectedHarness),
    [unifiedSessions, selectedHarness],
  );
  const scopedTotal = scopedSessions.length;
  const scopedSynced = useMemo(
    () => scopedSessions.filter((s) => s.state === "synced").length,
    [scopedSessions],
  );
  const syncCoverage = useMemo(
    () =>
      computeHonestSyncCoverage({
        scopedTotal,
        scopedLocallySynced: scopedSynced,
        isAllScope: selectedHarness === "all",
        hasCloudRemote: Boolean(defaultRemote),
        pendingUploadCommits,
        pendingUploadSessions,
      }),
    [
      scopedTotal,
      scopedSynced,
      selectedHarness,
      defaultRemote,
      pendingUploadCommits,
      pendingUploadSessions,
    ],
  );

  const selectedAgentInfo =
    selectedHarness === "all"
      ? null
      : filterAgents.find((a) => a.harness === selectedHarness) ?? null;
  const scopeTitle =
    selectedHarness === "all"
      ? tr.popover.allAgentsTitle
      : selectedAgentInfo?.displayName || getHarnessMeta(selectedHarness).displayName;

  const heroMetric = useMemo(
    () =>
      resolvePopoverHeroMetric(
        {
          syncCoverage,
          scopedTotal,
          isAllScope: selectedHarness === "all",
          isUploading,
          isError,
          uploadProgress,
          pendingUploadSessions,
          quotaSummary,
          quotaSubtitle: quotaDisplay.subtitle,
        },
        tr,
      ),
    [
      syncCoverage,
      scopedTotal,
      selectedHarness,
      isUploading,
      isError,
      uploadProgress,
      pendingUploadSessions,
      quotaSummary,
      quotaDisplay.subtitle,
      tr,
    ],
  );

  // Right Cloud Remote card fields
  const remoteTitle =
    quotaDisplay.providerBadge?.label ?? (defaultRemote?.name || tr.popover.localMode);

  const daemonLiveText =
    isUploading && uploadProgress && uploadProgress.totalObjects > 0
      ? tr.popover.daemonUploading(uploadProgress.completedObjects, uploadProgress.totalObjects)
      : isUploading
        ? tr.popover.stateSyncing
        : isError
          ? tr.popover.daemonSyncError
          : isPaused
            ? tr.popover.statePaused
            : isRunning && syncCoverage.hasCloudPending
              ? tr.popover.daemonPendingUpload
              : isRunning
                ? tr.popover.daemonWatching
                : tr.popover.stateStopped;

  const daemonDotTone = isError
    ? "danger"
    : isUploading || isPaused || syncCoverage.hasCloudPending
      ? "warn"
      : isRunning
        ? "healthy"
        : "muted";

  const transportBadge =
    defaultRemote?.encTier === "enterprise-kms"
      ? "KMS"
      : defaultRemote?.hasEncryptionPassphrase || defaultRemote?.encTier === "e2ee-passphrase"
        ? "E2EE"
        : (quotaReport?.packfileCount ?? 0) > 0
          ? tr.popover.packfileBadge
          : "Zstd";

  const remoteFooterStat = useMemo(() => {
    if (quotaSummary?.capBytes) {
      return {
        label: tr.popover.cloudCapacityLabel,
        value: formatQuotaBytes(quotaSummary.capBytes),
      };
    }
    if (quotaReport && quotaReport.totalUsedBytes > 0) {
      return {
        label: tr.popover.cloudCapacityLabel,
        value: formatQuotaBytes(quotaReport.totalUsedBytes),
      };
    }
    const count = Math.max(0, daemon?.state?.totalSyncs ?? effectiveHeatmap.todaySessions);
    return {
      label: tr.popover.todaySyncsLabel,
      value: tr.popover.todaySyncsCount(count),
    };
  }, [quotaSummary, quotaReport, daemon, effectiveHeatmap.todaySessions, tr]);

  const hasUpdate = Boolean(
    updateState &&
      (updateState.phase === "available" || updateState.phase === "readyToRestart"),
  );

  // Actions
  const handleTogglePin = async () => {
    const next = !pinned;
    setPinned(next);
    try {
      const res = await humaApi.setPopoverPinned(next);
      setPinned(Boolean(res.pinned));
    } catch {
      // Keep UI responsive even if backend command is not yet registered
    }
  };

  const handleQuickSync = async () => {
    if (syncing) return;
    setSyncing(true);
    setIpcError(null);
    try {
      await humaApi.daemonSyncNow();
      await loadPopoverData({ forceFull: true });
      void humaApi
        .listSessions({ includeLive: true })
        .then((sess) => setSessionsData(sess))
        .catch(() => {});
    } catch (err) {
      setIpcError(formatIpcError(err));
    } finally {
      setSyncing(false);
    }
  };

  const updateStripFade = useCallback(() => {
    const el = pillStripRef.current;
    if (!el) return;
    const left = el.scrollLeft > 2;
    const right = el.scrollLeft + el.clientWidth < el.scrollWidth - 2;
    setStripFade((prev) => (prev.left === left && prev.right === right ? prev : { left, right }));
  }, []);

  useEffect(() => {
    updateStripFade();
    const el = pillStripRef.current;
    if (!el || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(updateStripFade);
    observer.observe(el);
    return () => observer.disconnect();
  }, [updateStripFade, filterAgents.length, locale]);

  const handlePillStripWheel = (ev: WheelEvent<HTMLDivElement>) => {
    const el = pillStripRef.current;
    if (!el) return;
    if (Math.abs(ev.deltaY) > Math.abs(ev.deltaX) && el.scrollWidth > el.clientWidth) {
      el.scrollLeft += ev.deltaY;
      updateStripFade();
    }
  };

  const footerStatusText = useMemo(() => {
    if (isUploading && uploadProgress && uploadProgress.totalObjects > 0) {
      return tr.popover.daemonUploading(
        uploadProgress.completedObjects,
        uploadProgress.totalObjects,
      );
    }
    if (isUploading) return tr.popover.syncingLive;
    return tr.popover.updatedAt(formatLocalHourMinute(lastUpdatedAt));
  }, [isUploading, uploadProgress, lastUpdatedAt, tr]);

  const needsSetup = Boolean(bootstrap && (!bootstrap.onboardingCompleted || !bootstrap.initialized));

  return (
    <ConcaveShell docked={isMacDocked}>
      {/* Row 1: Top Action Bar */}
      <header className="pop-action-bar">
        <div className="pop-action-left">
          <button
            type="button"
            className="pop-open-pill"
            onClick={() =>
              void openMainWindow(
                selectedHarness === "all" ? "overview" : "sessions",
                selectedHarness === "all" ? undefined : selectedHarness,
              )
            }
          >
            <IconChevronLeft size={12} />
            <span>{tr.popover.openMainBtn}</span>
          </button>
          <span className="pop-action-title truncate">{tr.popover.syncInsightsTitle}</span>
        </div>

        <div className="pop-action-right">
          <button
            type="button"
            className={`pop-circle-btn ${pinned ? "is-pinned" : ""}`}
            aria-pressed={pinned}
            aria-label={pinned ? tr.popover.unpinTip : tr.popover.pinTip}
            title={pinned ? tr.popover.unpinTip : tr.popover.pinTip}
            onClick={() => void handleTogglePin()}
          >
            <IconPin size={12} filled={pinned} />
          </button>
          <button
            type="button"
            className="pop-circle-btn"
            aria-label={tr.popover.collapseTip}
            title={tr.popover.collapseTip}
            onClick={() => void hidePopover()}
          >
            <IconChevronUp size={13} />
          </button>
        </div>
      </header>

      {needsSetup ? (
        <>
          <div className="pop-setup-panel">
            <span className="pop-setup-emblem" aria-hidden="true">
              <HumaBirdMark size={28} />
            </span>
            <h2 className="pop-setup-title">{tr.popover.setupTitle}</h2>
            <p className="pop-setup-desc">{tr.popover.setupDesc}</p>
            <button
              type="button"
              className="pop-btn-primary"
              onClick={() => void openMainWindow("overview")}
            >
              {tr.popover.setupAction}
            </button>
          </div>

          <footer className="pop-footer">
            <button
              type="button"
              className="pop-footer-link"
              onClick={() => void quitApp()}
            >
              {tr.popover.menuQuit}
            </button>
            <div className="pop-footer-actions">
              <button
                type="button"
                className="pop-circle-btn"
                title={tr.popover.menuSettings}
                aria-label={tr.popover.menuSettings}
                onClick={() => void openMainWindow("settings")}
              >
                <IconSettings size={12} />
              </button>
            </div>
          </footer>
        </>
      ) : (
        <>
          {/* Row 2: Horizontal Single-Line Agent Filter Pill Strip */}
          <nav
            ref={pillStripRef}
            className={`pop-agent-strip ${stripFade.left ? "fade-left" : ""} ${stripFade.right ? "fade-right" : ""}`}
            role="tablist"
            aria-label={tr.sessions.filterByAgent}
            onScroll={updateStripFade}
            onWheel={handlePillStripWheel}
          >
            <button
              type="button"
              role="tab"
              aria-selected={selectedHarness === "all"}
              className={`pop-agent-btn ${selectedHarness === "all" ? "active" : ""}`}
              title={tr.sessions.allAgents}
              onClick={() => handleSelectHarness("all")}
            >
              <span className="huma-inline-mark huma-inline-mark-xs" aria-hidden="true">
                <HumaBirdMark size={12} />
              </span>
              <span className="pop-agent-btn-label">{tr.popover.overviewTab}</span>
            </button>

            {filterAgents.map((agent) => {
              const active = selectedHarness === agent.harness;
              const label = agent.displayName || getHarnessMeta(agent.harness).displayName;
              return (
                <button
                  key={agent.harness}
                  type="button"
                  role="tab"
                  aria-selected={active}
                  className={`pop-agent-btn ${active ? "active" : ""}`}
                  title={label}
                  onClick={() => handleSelectHarness(agent.harness)}
                >
                  <AgentIcon harness={agent.harness} variant="bare" size={13} inheritColor />
                  <span className="pop-agent-btn-label">{label}</span>
                </button>
              );
            })}
          </nav>

          {/* Compact Inline IPC Error Banner (shown only on transient IPC failure) */}
          {ipcError && (
            <div className="pop-error-banner" role="alert">
              <span className="pop-error-copy truncate" title={ipcError}>
                <IconAlert size={12} />
                <span className="truncate">{ipcError}</span>
              </span>
              <button
                type="button"
                className="pop-error-retry"
                onClick={() => void loadPopoverData({ forceFull: true })}
              >
                {tr.popover.retryBtn}
              </button>
            </div>
          )}

          {/* Row 3: Hero Dual-Column Section */}
          <section className="pop-hero-grid" aria-label={scopeTitle}>
            {/* Left Hero Column */}
            <div className="pop-hero-left">
              <div className="pop-scope-head">
                <span className="pop-scope-icon" aria-hidden="true">
                  {selectedHarness === "all" ? (
                    <HumaBirdMark size={14} />
                  ) : (
                    <AgentIcon harness={selectedHarness} variant="bare" size={15} />
                  )}
                </span>
                <span className="pop-scope-title truncate" title={scopeTitle}>
                  {scopeTitle}
                </span>
              </div>

              <div className="pop-metric-meta-row">
                <span className="pop-metric-label truncate">{heroMetric.label}</span>
                <span
                  className="pop-metric-meta tabular truncate"
                  title={quotaDisplay.subtitleTooltip || heroMetric.rightMeta}
                >
                  {heroMetric.rightMeta}
                </span>
              </div>

              <div className="pop-metric-value-row">
                <div className="pop-metric-pct-group">
                  <span className="pop-metric-pct tabular">{heroMetric.percentText}</span>
                  <span className="pop-metric-status">{heroMetric.statusText}</span>
                </div>
                <span className="pop-metric-baseline tabular truncate">
                  {heroMetric.baselineNote}
                </span>
              </div>

              <div className="pop-progress-track" aria-hidden="true">
                <span
                  className={`pop-progress-fill tone-${heroMetric.tone}`}
                  style={{ width: `${Math.min(100, Math.max(0, heroMetric.barPercent))}%` }}
                />
              </div>

              <div className="pop-kpi-strip tabular">
                <div className="pop-kpi-cell">
                  <span className="pop-kpi-label truncate">{tr.popover.kpiTurns1d}</span>
                  <span className="pop-kpi-value">
                    {formatCompactCount(effectiveHeatmap.todayTurns)}
                  </span>
                </div>
                <div className="pop-kpi-cell">
                  <span className="pop-kpi-label truncate">{tr.popover.kpiSessions30d}</span>
                  <span className="pop-kpi-value">
                    {formatCompactCount(effectiveHeatmap.last30dSessions)}
                  </span>
                </div>
                <div className="pop-kpi-cell">
                  <span className="pop-kpi-label truncate">{tr.popover.kpiTotalTurns}</span>
                  <span className="pop-kpi-value">
                    {formatCompactCount(effectiveHeatmap.totalTurns)}
                  </span>
                </div>
              </div>
            </div>

            {/* Right Elevated Frosted Glass Cloud Remote Card */}
            <button
              type="button"
              className="pop-remote-card"
              title={quotaDisplay.subtitleTooltip || tr.popover.openRemotesTip}
              onClick={() => void openMainWindow("remotes")}
            >
              <div className="pop-remote-top">
                <div className="pop-mini-head">
                  <span className="pop-card-label">
                    <span className="truncate">{tr.popover.cloudRemoteHeading}</span>
                  </span>
                </div>
                <div className="pop-remote-name truncate" title={remoteTitle}>
                  {remoteTitle}
                </div>
              </div>

              <div className="pop-remote-mid">
                <span className="pop-remote-state truncate" title={cleanDaemonError || daemonLiveText}>
                  <span className={`pop-live-dot ${daemonDotTone}`} />
                  <span className="truncate">{daemonLiveText}</span>
                </span>
                <span className="pop-remote-chip-pill">{transportBadge}</span>
              </div>

              <div className="pop-remote-bottom">
                <span className="pop-remote-emblem" aria-hidden="true">
                  {quotaDisplay.providerBadge ? (
                    renderPopoverProviderIcon(quotaDisplay.providerBadge.icon, 14)
                  ) : (
                    <HumaBirdMark size={13} />
                  )}
                </span>
                <div className="pop-remote-stat tabular">
                  <span className="pop-remote-stat-label truncate">{remoteFooterStat.label}</span>
                  <span className="pop-remote-stat-val truncate">{remoteFooterStat.value}</span>
                </div>
              </div>
            </button>
          </section>

          {/* Row 4: 30-Day Activity 24-Bar Monochrome Histogram Strip */}
          <ActivityHistogram
            days={effectiveHeatmap.days}
            last30dTurns={effectiveHeatmap.last30dTurns}
            todayTurns={effectiveHeatmap.todayTurns}
            tr={tr}
          />

          {/* Row 5: Interactive 7x26 Session Activity Heatmap */}
          <ActivityHeatmap
            days={effectiveHeatmap.days}
            mode={heatmapMode}
            onModeChange={setHeatmapMode}
            locale={locale}
            tr={tr}
          />

          {/* Row 6: Minimal Footer */}
          <footer className="pop-footer">
            <span className="pop-footer-status tabular truncate" title={footerStatusText}>
              {isUploading && <span className="pop-live-dot warn pulse" aria-hidden="true" />}
              <span className="truncate">{footerStatusText}</span>
            </span>

            <div className="pop-footer-actions">
              <button
                type="button"
                className="pop-circle-btn"
                title={tr.popover.syncNowTip}
                aria-label={tr.popover.syncNowTip}
                disabled={syncing}
                onClick={() => void handleQuickSync()}
              >
                <IconSync size={12} className={isUploading ? "spin" : undefined} />
              </button>
              <button
                type="button"
                className="pop-circle-btn"
                title={tr.popover.menuSettings}
                aria-label={tr.popover.menuSettings}
                onClick={() => void openMainWindow("settings")}
              >
                <IconSettings size={12} />
                {hasUpdate && <span className="pop-update-dot" aria-hidden="true" />}
              </button>
            </div>
          </footer>
        </>
      )}
    </ConcaveShell>
  );
}
