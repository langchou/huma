import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { AgentSelect } from "../components/AgentSelect.tsx";
import {
  HumaBirdMark,
  IconAlert,
  IconArrowDown,
  IconArrowUp,
  IconBranch,
  IconChevronRight,
  IconChevronUp,
  IconCloudflare,
  IconExternalWindow,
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
import type { HeatmapMode } from "../lib/activity.ts";
import { filterConnectedAgents, filterDetectedAgents } from "../lib/agent-icons-data.ts";
import { formatRelativeTime, getTranslations } from "../lib/i18n.ts";
import { formatIpcError, humaApi, isTauriRuntime, stripAnsi, subscribeEvent } from "../lib/ipc.ts";
import {
  computeHonestSyncCoverage,
  computePullProgressPercent,
  formatPopoverPullLaneText,
  formatPopoverPullSummary,
  formatPopoverUploadLaneText,
  formatQuotaBytes,
  getQuotaMeterSummary,
  invalidateCachedRemoteQuota,
  isDaemonPulling,
  isDaemonUploading,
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
import { formatPopoverUpdatePill } from "../lib/update-helpers.ts";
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
            humaApi
              .updateGetState()
              .then((upd) => {
                if (loadSeqRef.current === seq) setUpdateState(upd);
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
    let lastPulledRefreshAt = 0;
    let pulledRefreshTimer: ReturnType<typeof setTimeout> | null = null;

    const triggerPulledRefresh = () => {
      if (!active) return;
      lastPulledRefreshAt = Date.now();
      void humaApi
        .listSessions({ includeLive: false })
        .then((sess) => {
          if (active) {
            setSessionsData(sess);
            setLastUpdatedAt(new Date());
          }
        })
        .catch(() => {});
      void fetchHeatmap(selectedHarnessRef.current);
    };

    const schedulePulledRefresh = () => {
      const elapsed = Date.now() - lastPulledRefreshAt;
      if (elapsed >= 1500) {
        if (pulledRefreshTimer) {
          clearTimeout(pulledRefreshTimer);
          pulledRefreshTimer = null;
        }
        triggerPulledRefresh();
      } else if (!pulledRefreshTimer) {
        pulledRefreshTimer = setTimeout(() => {
          pulledRefreshTimer = null;
          triggerPulledRefresh();
        }, 1500 - elapsed);
      }
    };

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
        subscribeEvent("sync:pulled", () => {
          if (!active) return;
          schedulePulledRefresh();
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
      if (pulledRefreshTimer) {
        clearTimeout(pulledRefreshTimer);
        pulledRefreshTimer = null;
      }
      for (const u of unlisteners) u();
    };
  }, [fetchHeatmap, loadPopoverData, refreshQuotaAsync]);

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

  // Esc collapses popover cleanly (unless a nested dropdown already handled Escape)
  useEffect(() => {
    const onKeyDown = (ev: KeyboardEvent) => {
      if (ev.key === "Escape" && !ev.defaultPrevented) {
        ev.preventDefault();
        void hidePopover();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, []);

  // Derived sessions & agent filter list
  const unifiedSessions = useMemo(
    () => buildUnifiedSessions(sessionsData, config?.deviceId, config?.deviceName),
    [sessionsData, config?.deviceId, config?.deviceName],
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

  // Daemon, pull & upload state derivation
  const isRunning = Boolean(daemon?.running);
  const isPaused = Boolean(daemon?.state?.paused || daemon?.state?.phase === "paused");
  const cleanDaemonError = daemon?.state?.lastError
    ? stripAnsi(daemon.state.lastError).trim()
    : "";
  const isError = Boolean(daemon?.state?.phase === "error" || cleanDaemonError);
  const pullProgress = daemon?.state?.pullProgress ?? null;
  const uploadProgress = daemon?.state?.uploadProgress ?? null;
  const isPulling = isDaemonPulling(daemon?.state);
  const isUploading = !isPulling && (syncing || isDaemonUploading(daemon?.state));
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
  const scopedRemoteSessionsCount = useMemo(
    () => scopedSessions.filter((s) => s.isCrossDevice).length,
    [scopedSessions],
  );
  const remoteSessionsCount =
    selectedHarness === "all"
      ? Math.max(daemon?.state?.remoteSessionsCount ?? 0, scopedRemoteSessionsCount)
      : scopedRemoteSessionsCount;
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

  // Upload lane coverage (strictly monotonic via resolvePopoverHeroMetric; never divides wave objects)
  const uploadMetric = useMemo(
    () =>
      resolvePopoverHeroMetric(
        {
          syncCoverage,
          scopedTotal,
          isAllScope: selectedHarness === "all",
          isUploading,
          isPulling: false,
          isError,
          uploadProgress,
          pullProgress: null,
          pendingUploadSessions,
          remoteSessionsCount: 0,
          quotaSummary: null,
          quotaSubtitle: "",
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
      tr,
    ],
  );

  // Unified Local <-> Cloud Bidirectional Sync Card derived display
  const remoteLabel =
    quotaDisplay.providerBadge?.label ?? (defaultRemote?.name || tr.popover.localMode);

  const singleStorageReadout = useMemo(() => {
    if (!defaultRemote) return null;
    if (quotaSummary?.compactLabel) return quotaSummary.compactLabel;
    if (quotaReport && quotaReport.totalUsedBytes > 0) {
      return formatQuotaBytes(quotaReport.totalUsedBytes);
    }
    return null;
  }, [defaultRemote, quotaSummary, quotaReport]);

  const statusPill = useMemo(() => {
    if (!defaultRemote) {
      return { label: tr.popover.statusNotConfigured, tone: "muted" as const, pulse: false };
    }
    if (isError) {
      return { label: tr.popover.daemonSyncError, tone: "danger" as const, pulse: false };
    }
    if (isPulling) {
      return { label: tr.popover.statePulling, tone: "pull" as const, pulse: true };
    }
    if (isUploading) {
      return { label: tr.popover.stateSyncing, tone: "warn" as const, pulse: true };
    }
    if (isPaused) {
      return { label: tr.popover.statePaused, tone: "warn" as const, pulse: false };
    }
    if (!isRunning) {
      return { label: tr.popover.stateStopped, tone: "muted" as const, pulse: false };
    }
    if (syncCoverage.hasPendingWork) {
      return { label: tr.popover.daemonPendingUpload, tone: "warn" as const, pulse: false };
    }
    return { label: tr.popover.syncedStatus, tone: "healthy" as const, pulse: false };
  }, [
    defaultRemote,
    isError,
    isPulling,
    isUploading,
    isPaused,
    isRunning,
    syncCoverage.hasPendingWork,
    tr,
  ]);

  const uploadLaneText = useMemo(
    () =>
      formatPopoverUploadLaneText(
        {
          syncCoverage,
          scopedTotal,
          isAllScope: selectedHarness === "all",
          hasCloudRemote: Boolean(defaultRemote),
          isUploading,
          uploadProgress,
          pendingUploadSessions,
        },
        tr,
      ),
    [
      syncCoverage,
      scopedTotal,
      selectedHarness,
      defaultRemote,
      isUploading,
      uploadProgress,
      pendingUploadSessions,
      tr,
    ],
  );
  const uploadLanePercent =
    scopedTotal > 0 || syncCoverage.hasPendingWork || isUploading ? uploadMetric.percentText : "";

  const pullPct = computePullProgressPercent(pullProgress);
  const pullLaneText = useMemo(
    () =>
      formatPopoverPullLaneText(
        {
          isPulling,
          pullProgress,
          remoteSessionsCount,
        },
        tr,
      ),
    [isPulling, pullProgress, remoteSessionsCount, tr],
  );
  const isZh = locale === "zh-CN";
  const lastPullRel = daemon?.state?.lastPullAt
    ? formatRelativeTime(daemon.state.lastPullAt, locale)
    : null;
  const idlePullSyncedLabel = lastPullRel
    ? isZh
      ? `已同步 · ${lastPullRel}`
      : `Synced · ${lastPullRel}`
    : null;
  const idleCrossDeviceCompact =
    remoteSessionsCount > 0
      ? isZh
        ? `${remoteSessionsCount} 跨设备`
        : `${remoteSessionsCount} remote`
      : null;
  const pullLaneDetailText =
    isPulling || isError
      ? pullLaneText
      : (idleCrossDeviceCompact ?? idlePullSyncedLabel ?? pullLaneText);
  const pullLaneValue = isPulling
    ? pullPct !== null
      ? `${pullPct}%`
      : ""
    : idleCrossDeviceCompact
      ? (idlePullSyncedLabel ?? "")
      : "";
  const hasPullHistory = Boolean(daemon?.state?.lastPullAt) || remoteSessionsCount > 0;

  const updatePill = useMemo(
    () => formatPopoverUpdatePill(updateState, tr),
    [updateState, tr],
  );

  const handleOpenUpdater = useCallback(() => {
    void openMainWindow("settings", undefined, { tab: "updates", openUpdateModal: true });
  }, []);

  const updatePillNode = updatePill ? (
    <button
      type="button"
      data-kubai-trigger
      className={`pop-update-pill tabular${
        updatePill.tone === "error"
          ? " is-error"
          : updatePill.tone === "progress"
            ? " is-progress"
            : updatePill.tone === "ready"
              ? " is-ready"
              : ""
      }`}
      title={updatePill.tooltip}
      aria-label={updatePill.tooltip}
      onClick={handleOpenUpdater}
    >
      {updatePill.tone === "error" ? (
        <IconAlert size={11} className="pop-update-pill-icon" />
      ) : updatePill.tone === "progress" ? (
        <IconSync size={10} className="pop-update-pill-icon spin" />
      ) : (
        <IconArrowUp size={11} className="pop-update-pill-icon" />
      )}
      <span className="pop-update-pill-label truncate">{updatePill.label}</span>
    </button>
  ) : null;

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

  const footerStatusText = useMemo(() => {
    if (isPulling) {
      return formatPopoverPullSummary(pullProgress, tr);
    }
    if (isUploading && uploadProgress && uploadProgress.totalObjects > 0) {
      return tr.popover.daemonUploading(
        uploadProgress.completedObjects,
        uploadProgress.totalObjects,
      );
    }
    if (isUploading) return tr.popover.syncingLive;
    return tr.popover.updatedAt(formatLocalHourMinute(lastUpdatedAt));
  }, [isPulling, pullProgress, isUploading, uploadProgress, lastUpdatedAt, tr]);

  const needsSetup = Boolean(bootstrap && (!bootstrap.onboardingCompleted || !bootstrap.initialized));

  return (
    <ConcaveShell docked={isMacDocked}>
      {/* Row 1: Top Action Bar */}
      <header className="pop-action-bar">
        <div className="pop-action-left">
          <button
            type="button"
            data-kubai-trigger
            className="pop-open-pill"
            onClick={() =>
              void openMainWindow(
                selectedHarness === "all" ? "overview" : "sessions",
                selectedHarness === "all" ? undefined : selectedHarness,
              )
            }
          >
            <IconExternalWindow size={12} />
            <span>{tr.popover.openMainBtn}</span>
          </button>
          <span className="pop-action-title truncate">{tr.popover.syncInsightsTitle}</span>
        </div>

        <div className="pop-action-right">
          <button
            type="button"
            data-kubai-trigger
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
            data-kubai-trigger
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
              {updatePillNode}
              <button
                type="button"
                data-kubai-trigger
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
          {/* Row 2: Zero-Scroll Searchable Agent Scope Selector */}
          <div className="pop-agent-row">
            <AgentSelect
              variant="popover"
              searchable
              className="pop-agent-select"
              value={selectedHarness}
              agents={filterAgents}
              countsByAgent={sessionCountsByHarness}
              totalCount={unifiedSessions.length}
              allLabel={tr.sessions.allAgents}
              ariaLabel={tr.sessions.filterByAgent}
              searchPlaceholder={tr.sessions.agentSearchPlaceholder}
              emptySearchLabel={tr.sessions.agentSearchEmpty}
              allIcon={
                <span className="huma-inline-mark huma-inline-mark-xs" aria-hidden="true">
                  <HumaBirdMark size={12} />
                </span>
              }
              triggerMeta={
                selectedHarness === "all" && filterAgents.length > 0
                  ? tr.sessions.agentCountBadge(filterAgents.length)
                  : undefined
              }
              maxHeight={232}
              onChange={handleSelectHarness}
            />
            {selectedHarness !== "all" && (
              <button
                type="button"
                className="pop-agent-reset-btn"
                title={tr.sessions.allAgents}
                onClick={() => handleSelectHarness("all")}
              >
                {tr.popover.overviewTab}
              </button>
            )}
          </div>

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

          {/* Centered Minimalist 2-Section Body: Bidirectional Sync Card + Activity Heatmap */}
          <div className="pop-body-stack">
            {/* Section 1: Unified Local <-> Cloud Bidirectional Sync Card */}
            <section className="pop-sync-card" aria-label={tr.popover.syncCoverage}>
              <div className="pop-sync-head">
                <button
                  type="button"
                  data-kubai-trigger
                  className="pop-sync-remote-btn"
                  title={quotaDisplay.subtitleTooltip || tr.popover.openRemotesTip}
                  onClick={() => void openMainWindow("remotes")}
                >
                  <span className="pop-sync-remote-icon" aria-hidden="true">
                    {quotaDisplay.providerBadge ? (
                      renderPopoverProviderIcon(quotaDisplay.providerBadge.icon, 13)
                    ) : (
                      <HumaBirdMark size={13} />
                    )}
                  </span>
                  <span className="pop-sync-remote-meta">
                    <span className="pop-sync-remote-name truncate">{remoteLabel}</span>
                    {singleStorageReadout && (
                      <span className="pop-sync-remote-quota tabular truncate">
                        {singleStorageReadout}
                      </span>
                    )}
                  </span>
                </button>

                <span
                  className={`pop-status-pill tone-${statusPill.tone}`}
                  title={cleanDaemonError || statusPill.label}
                >
                  <span
                    className={`pop-live-dot ${statusPill.tone} ${statusPill.pulse ? "pulse" : ""}`}
                    aria-hidden="true"
                  />
                  <span>{statusPill.label}</span>
                </span>
              </div>

              {defaultRemote ? (
                <div className="pop-sync-lanes">
                  {/* Upload Lane (Local -> Cloud) */}
                  <div className="pop-sync-lane">
                    <div className="pop-lane-head">
                      <span className="pop-lane-label">
                        <IconArrowUp size={11} className="pop-lane-icon" />
                        <span>{tr.popover.laneUpload}</span>
                      </span>
                      <span className="pop-lane-readout tabular">
                        <span className="pop-lane-detail truncate" title={uploadLaneText}>
                          {uploadLaneText}
                        </span>
                        {uploadLanePercent && (
                          <span className="pop-lane-value">{uploadLanePercent}</span>
                        )}
                      </span>
                    </div>
                    <div className="pop-progress-track" aria-hidden="true">
                      <span
                        className={`pop-progress-fill ${
                          isError
                            ? "tone-danger"
                            : isUploading
                              ? "tone-healthy is-active"
                              : `tone-${uploadMetric.tone}`
                        }`}
                        style={{
                          width: `${Math.min(100, Math.max(0, uploadMetric.barPercent))}%`,
                        }}
                      />
                    </div>
                  </div>

                  {/* Download / Pull Lane (Cloud -> Local) */}
                  <div className="pop-sync-lane">
                    <div className="pop-lane-head">
                      <span className="pop-lane-label">
                        <IconArrowDown size={11} className="pop-lane-icon" />
                        <span>{tr.popover.laneDownload}</span>
                      </span>
                      <span className="pop-lane-readout tabular">
                        <span
                          className="pop-lane-detail truncate"
                          title={
                            lastPullRel && !isPulling
                              ? `${pullLaneText} · ${tr.daemon.lastPull} ${lastPullRel}`
                              : pullLaneText
                          }
                        >
                          {pullLaneDetailText}
                        </span>
                        {pullLaneValue && (
                          <span className={`pop-lane-value ${isPulling ? "" : "muted"}`}>
                            {pullLaneValue}
                          </span>
                        )}
                      </span>
                    </div>
                    <div className="pop-progress-track" aria-hidden="true">
                      <span
                        className={`pop-progress-fill ${
                          isPulling
                            ? `tone-healthy is-active ${pullPct === null ? "is-indeterminate" : ""}`
                            : isError
                              ? "tone-danger"
                              : "tone-idle"
                        }`}
                        style={
                          isPulling
                            ? pullPct !== null
                              ? { width: `${Math.min(100, Math.max(2, pullPct))}%` }
                              : undefined
                            : { width: isError || hasPullHistory ? "100%" : "0%" }
                        }
                      />
                    </div>
                  </div>

                  {cleanDaemonError && (
                    <div className="pop-sync-error" role="alert" title={cleanDaemonError}>
                      <IconAlert size={11} />
                      <span className="truncate">{cleanDaemonError}</span>
                    </div>
                  )}
                </div>
              ) : (
                <div className="pop-sync-lanes">
                  <div className="pop-sync-lane">
                    <div className="pop-lane-head">
                      <span className="pop-lane-label">
                        <IconArrowUp size={11} className="pop-lane-icon" />
                        <span>{tr.popover.laneUpload}</span>
                      </span>
                      <span className="pop-lane-readout tabular">
                        <span className="pop-lane-detail truncate">{uploadLaneText}</span>
                        {uploadLanePercent && (
                          <span className="pop-lane-value">{uploadLanePercent}</span>
                        )}
                      </span>
                    </div>
                    <div className="pop-progress-track" aria-hidden="true">
                      <span
                        className={`pop-progress-fill tone-${uploadMetric.tone}`}
                        style={{
                          width: `${Math.min(100, Math.max(0, uploadMetric.barPercent))}%`,
                        }}
                      />
                    </div>
                  </div>

                  <button
                    type="button"
                    data-kubai-trigger
                    className="pop-local-cta"
                    onClick={() => void openMainWindow("remotes")}
                  >
                    <span className="truncate">{tr.popover.configureRemoteCta}</span>
                    <IconChevronRight size={12} />
                  </button>
                </div>
              )}
            </section>

            {/* Section 2: Interactive 7x26 Session Activity Heatmap */}
            <div className="pop-heatmap-card">
              <ActivityHeatmap
                days={effectiveHeatmap.days}
                mode={heatmapMode}
                onModeChange={setHeatmapMode}
                locale={locale}
                tr={tr}
              />
            </div>
          </div>

          {/* Row 6: Minimal Footer */}
          <footer className="pop-footer">
            <span className="pop-footer-status tabular truncate" title={footerStatusText}>
              {isPulling ? (
                <span className="pop-live-dot pull pulse" aria-hidden="true" />
              ) : isUploading ? (
                <span className="pop-live-dot warn pulse" aria-hidden="true" />
              ) : null}
              <span className="truncate">{footerStatusText}</span>
            </span>

            <div className="pop-footer-actions">
              {updatePillNode}
              <button
                type="button"
                data-kubai-trigger
                className="pop-circle-btn"
                title={tr.popover.syncNowTip}
                aria-label={tr.popover.syncNowTip}
                disabled={syncing || isPulling}
                onClick={() => void handleQuickSync()}
              >
                <IconSync size={12} className={isPulling || isUploading ? "spin" : undefined} />
              </button>
              <button
                type="button"
                data-kubai-trigger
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
      )}
    </ConcaveShell>
  );
}
