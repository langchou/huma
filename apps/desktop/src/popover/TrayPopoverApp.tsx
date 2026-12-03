import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { AgentIcon } from "../components/AgentIcon.tsx";
import {
  ActivityTrendChart,
  HumaIsometricIllustration,
  QuotaDonutRing,
} from "../components/EditorialVisuals.tsx";
import {
  HumaBirdMark,
  IconArrowUp,
  IconCheck,
  IconMoreHorizontal,
  IconPause,
  IconPlay,
  IconPower,
  IconSettings,
  IconSync,
} from "../components/Icons.tsx";
import {
  buildActivitySeries,
  filterCommitsByHarness,
  type ActivityMode,
} from "../lib/activity.ts";
import { filterDetectedAgents } from "../lib/agent-icons-data.ts";
import { getHarnessMeta, getTranslations } from "../lib/i18n.ts";
import { humaApi, subscribeEvent } from "../lib/ipc.ts";
import { formatQuotaBytes, getQuotaMeterSummary, isQuotaSupportedRemote } from "../lib/quota-helpers.ts";
import {
  hidePopover,
  openMainWindow,
  quitApp,
  readInitialTheme,
  THEME_STORAGE_KEY,
} from "../lib/tauri.ts";
import type {
  AppBootstrap,
  ConfiguredRemote,
  DaemonStatusReport,
  DesktopUpdateState,
  DetectedHarnessInfo,
  GitLogEntry,
  HarnessType,
  HumaConfig,
  ListSessionsResult,
  Locale,
  RemoteQuotaReport,
  StatusReport,
  ThemePreference,
} from "../lib/types.ts";
import { buildUnifiedSessions } from "../views/SessionsView.tsx";

const MAX_INLINE_AGENTS = 4;

export function TrayPopoverApp() {
  const [theme, setTheme] = useState<ThemePreference>(readInitialTheme);
  const [locale, setLocale] = useState<Locale>("en");
  const [bootstrap, setBootstrap] = useState<AppBootstrap | null>(null);
  const [config, setConfig] = useState<HumaConfig | null>(null);
  const [status, setStatus] = useState<StatusReport | null>(null);
  const [harnesses, setHarnesses] = useState<DetectedHarnessInfo[]>([]);
  const [daemon, setDaemon] = useState<DaemonStatusReport | null>(null);
  const [sessionsData, setSessionsData] = useState<ListSessionsResult | null>(null);
  const [commits, setCommits] = useState<GitLogEntry[]>([]);
  const [remotes, setRemotes] = useState<ConfiguredRemote[]>([]);
  const [quotaReport, setQuotaReport] = useState<RemoteQuotaReport | null>(null);
  const [updateState, setUpdateState] = useState<DesktopUpdateState | null>(null);

  const [selectedHarness, setSelectedHarness] = useState<HarnessType | "all">("all");
  const [activityMode, setActivityMode] = useState<ActivityMode>("day");
  const [syncing, setSyncing] = useState(false);
  const [daemonBusy, setDaemonBusy] = useState(false);
  const [moreAgentsOpen, setMoreAgentsOpen] = useState(false);
  const [utilMenuOpen, setUtilMenuOpen] = useState(false);

  const shellRef = useRef<HTMLDivElement | null>(null);
  const tr = useMemo(() => getTranslations(locale), [locale]);

  // Apply theme to document root & stay synced when main window changes theme
  useEffect(() => {
    document.documentElement.dataset.theme = theme;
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
    async (remoteList: ConfiguredRemote[], defaultName?: string | null) => {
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
        const rep = await humaApi.getRemoteQuota(target.name);
        setQuotaReport(rep.supported ? rep : null);
      } catch {
        // Non-fatal; popover renders cleanly without blocking
      }
    },
    [],
  );

  const loadPopoverData = useCallback(async () => {
    try {
      const boot = await humaApi.getAppBootstrap();
      setBootstrap(boot);
      setLocale(boot.locale);

      if (!boot.onboardingCompleted || !boot.initialized) {
        const [daeRes, updRes] = await Promise.allSettled([
          humaApi.getDaemonStatus(),
          humaApi.updateGetState(),
        ]);
        if (daeRes.status === "fulfilled") setDaemon(daeRes.value);
        if (updRes.status === "fulfilled") setUpdateState(updRes.value);
        return;
      }

      const [cfgRes, stRes, harRes, daeRes, sessRes, logRes, remRes, updRes] =
        await Promise.allSettled([
          humaApi.getConfig(),
          humaApi.getStatus({ includeLive: true }),
          humaApi.detectHarnesses(),
          humaApi.getDaemonStatus(),
          humaApi.listSessions({ includeLive: true }),
          humaApi.gitLog({ limit: 200, all: true }),
          humaApi.listRemotes(),
          humaApi.updateGetState(),
        ]);

      if (cfgRes.status === "fulfilled") setConfig(cfgRes.value);
      if (stRes.status === "fulfilled") setStatus(stRes.value);
      if (harRes.status === "fulfilled") setHarnesses(harRes.value.harnesses);
      if (daeRes.status === "fulfilled") setDaemon(daeRes.value);
      if (sessRes.status === "fulfilled") setSessionsData(sessRes.value);
      if (logRes.status === "fulfilled") setCommits(logRes.value.entries);
      if (updRes.status === "fulfilled") setUpdateState(updRes.value);
      if (remRes.status === "fulfilled") {
        setRemotes(remRes.value.remotes);
        void refreshQuotaAsync(remRes.value.remotes, remRes.value.defaultRemote);
      }
    } catch {
      // Fail quietly inside tray popover
    }
  }, [refreshQuotaAsync]);

  useEffect(() => {
    void loadPopoverData();
  }, [loadPopoverData]);

  // Subscribe to Tauri push events
  useEffect(() => {
    let active = true;
    const unlisteners: Array<() => void> = [];

    const setup = async () => {
      const subs = await Promise.all([
        subscribeEvent("popover:shown", () => {
          if (!active) return;
          setTheme(readInitialTheme());
          setMoreAgentsOpen(false);
          setUtilMenuOpen(false);
          void loadPopoverData();
        }),
        subscribeEvent("daemon:state-changed", (payload) => {
          if (active) setDaemon(payload);
        }),
        subscribeEvent("update:state-changed", (payload) => {
          if (active) setUpdateState(payload);
        }),
        subscribeEvent("git:operation-status", (payload) => {
          if (active && payload.op === "sync") {
            setSyncing(payload.running);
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
  }, [loadPopoverData]);

  // Esc hides open dropdown first, then hides popover window; outside click closes dropdowns
  useEffect(() => {
    const onKeyDown = (ev: KeyboardEvent) => {
      if (ev.key === "Escape") {
        if (moreAgentsOpen || utilMenuOpen) {
          ev.preventDefault();
          setMoreAgentsOpen(false);
          setUtilMenuOpen(false);
          return;
        }
        ev.preventDefault();
        void hidePopover();
      }
    };
    const onPointerDown = (ev: MouseEvent) => {
      if (!moreAgentsOpen && !utilMenuOpen) return;
      const target = ev.target as HTMLElement | null;
      if (
        target?.closest(".pop-float-menu") ||
        target?.closest(".pop-more-trigger") ||
        target?.closest(".pop-util-trigger")
      ) {
        return;
      }
      setMoreAgentsOpen(false);
      setUtilMenuOpen(false);
    };
    window.addEventListener("keydown", onKeyDown);
    document.addEventListener("mousedown", onPointerDown);
    return () => {
      window.removeEventListener("keydown", onKeyDown);
      document.removeEventListener("mousedown", onPointerDown);
    };
  }, [moreAgentsOpen, utilMenuOpen]);

  // Derived real Huma session, agent, and commit metrics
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

  const slugToHarness = useMemo(() => {
    const map = new Map<string, HarnessType>();
    for (const s of unifiedSessions) {
      map.set(s.slug, s.harness);
      map.set(`${s.projectFingerprint}/${s.slug}`, s.harness);
    }
    return map;
  }, [unifiedSessions]);

  // Installed/session-backed agents ranked by session count descending (never shows uninstalled)
  const installedAgents = useMemo(() => {
    const visible = filterDetectedAgents(harnesses, sessionCountsByHarness);
    return [...visible].sort(
      (a, b) => (sessionCountsByHarness[b.harness] ?? 0) - (sessionCountsByHarness[a.harness] ?? 0),
    );
  }, [harnesses, sessionCountsByHarness]);

  // Keep selected agent visible in the top inline pills (max 4 inline + overflow dropdown)
  const { inlineAgents, overflowAgents } = useMemo(() => {
    const primary = installedAgents.slice(0, MAX_INLINE_AGENTS);
    const rest = installedAgents.slice(MAX_INLINE_AGENTS);
    if (
      selectedHarness !== "all" &&
      !primary.some((a) => a.harness === selectedHarness) &&
      rest.some((a) => a.harness === selectedHarness)
    ) {
      const picked = rest.find((a) => a.harness === selectedHarness)!;
      const displaced = primary[primary.length - 1];
      const nextPrimary = [...primary.slice(0, MAX_INLINE_AGENTS - 1), picked];
      const nextRest = [
        ...(displaced ? [displaced] : []),
        ...rest.filter((a) => a.harness !== selectedHarness),
      ];
      return { inlineAgents: nextPrimary, overflowAgents: nextRest };
    }
    return { inlineAgents: primary, overflowAgents: rest };
  }, [installedAgents, selectedHarness]);

  const scopedCommits = useMemo(
    () => filterCommitsByHarness(commits, selectedHarness, slugToHarness),
    [commits, selectedHarness, slugToHarness],
  );

  const activitySeries = useMemo(
    () => buildActivitySeries(scopedCommits, activityMode, Date.now(), locale),
    [scopedCommits, activityMode, locale],
  );

  const totalSessions = unifiedSessions.length;
  const syncedSessions = useMemo(
    () => unifiedSessions.filter((s) => s.state === "synced").length,
    [unifiedSessions],
  );
  const modifiedOrUntrackedCount = Math.max(0, totalSessions - syncedSessions);
  const pendingUploadCommits = daemon?.state?.pendingUploadCommits ?? 0;
  const totalPending = pendingUploadCommits + modifiedOrUntrackedCount;

  const selectedAgentInfo =
    selectedHarness === "all"
      ? null
      : installedAgents.find((a) => a.harness === selectedHarness) ?? null;
  const selectedAgentCount =
    selectedHarness === "all" ? totalSessions : sessionCountsByHarness[selectedHarness] ?? 0;
  const heroLabel =
    selectedHarness === "all"
      ? tr.popover.syncedSessions
      : selectedAgentInfo?.displayName || getHarnessMeta(selectedHarness).displayName;
  const heroValue = selectedHarness === "all" ? totalSessions : selectedAgentCount;
  const heroPct =
    selectedHarness === "all"
      ? totalSessions > 0
        ? Math.round((syncedSessions / totalSessions) * 100)
        : 100
      : totalSessions > 0
        ? Math.round((selectedAgentCount / totalSessions) * 100)
        : 0;

  // Quota card derivation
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

  const quotaDisplayValue = (() => {
    if (!defaultRemote) return tr.popover.quotaLocal;
    if (!quotaSummary) {
      return isQuotaSupportedRemote(defaultRemote)
        ? "—"
        : tr.popover.quotaLocal;
    }
    if (quotaSummary.displayPercent !== null) {
      const pct = quotaSummary.displayPercent;
      return pct >= 10 || pct === 0 ? `${Math.round(pct)}%` : `${pct.toFixed(1)}%`;
    }
    return formatQuotaBytes(quotaReport?.totalUsedBytes ?? 0);
  })();

  const quotaSubText = (() => {
    if (!defaultRemote) return tr.popover.quotaNoRemote;
    if (quotaSummary && quotaReport) {
      const usedShort =
        quotaReport.totalUsedBytes >= 1_000_000_000
          ? `${(quotaReport.totalUsedBytes / 1_000_000_000).toFixed(1).replace(/\.0$/, "")} GB`
          : formatQuotaBytes(quotaReport.totalUsedBytes);
      const compactPair = quotaSummary.capBytes
        ? `${usedShort} / ${formatQuotaBytes(quotaSummary.capBytes)}`
        : usedShort;
      return `${compactPair} · ${defaultRemote.name}`;
    }
    return defaultRemote.name;
  })();

  // Daemon sync card derivation
  const isRunning = Boolean(daemon?.running);
  const isPaused = Boolean(daemon?.state?.paused || daemon?.state?.phase === "paused");
  const isError = Boolean(daemon?.state?.phase === "error" || daemon?.state?.lastError);
  const isUploading = syncing || daemon?.state?.phase === "uploading" || daemon?.state?.phase === "snapshotting";
  const idleSeconds = daemon?.state?.idleSeconds ?? config?.idleSeconds ?? 45;
  const transportTag = defaultRemote?.hasEncryptionPassphrase ? "E2EE" : "Zstd";

  const syncDotClass = !isRunning
    ? "muted"
    : isError
      ? "crimson"
      : isPaused
        ? "terracotta"
        : "sage";
  const syncBadgeLabel = !isRunning
    ? tr.popover.offBadge
    : isError
      ? tr.popover.errorBadge
      : isPaused
        ? tr.popover.pausedBadge
        : tr.popover.liveBadge;
  const syncBigState = !isRunning
    ? tr.popover.stateStopped
    : isUploading
      ? tr.popover.stateSyncing
      : isPaused
        ? tr.popover.statePaused
        : tr.popover.stateAuto;
  const syncSubText = !isRunning
    ? tr.popover.clickToStart
    : isPaused
      ? tr.popover.clickToResume
      : tr.popover.idleSub(idleSeconds, transportTag);

  const hasUpdate =
    updateState &&
    (updateState.phase === "available" || updateState.phase === "readyToRestart");

  // Actions
  const handleQuickSync = async () => {
    if (syncing) return;
    setSyncing(true);
    try {
      await humaApi.daemonSyncNow();
      await loadPopoverData();
    } catch {
      // ignore transient error inside compact popover
    } finally {
      setSyncing(false);
    }
  };

  const handleToggleSyncCard = async () => {
    if (daemonBusy) return;
    setDaemonBusy(true);
    try {
      if (!isRunning) {
        await humaApi.daemonStart({
          idleSeconds: config?.idleSeconds,
          intervalSeconds: config?.intervalSeconds,
        });
      } else if (isPaused) {
        await humaApi.daemonResume();
      } else {
        await humaApi.daemonPause();
      }
      const next = await humaApi.getDaemonStatus();
      setDaemon(next);
    } catch {
      // non-fatal
    } finally {
      setDaemonBusy(false);
    }
  };

  const handleCheckUpdates = async () => {
    setUtilMenuOpen(false);
    try {
      await humaApi.updateCheck(true);
    } catch {
      // open updates settings regardless
    }
    await openMainWindow("settings");
  };

  const needsSetup = Boolean(bootstrap && (!bootstrap.onboardingCompleted || !bootstrap.initialized));

  return (
    <div className="popover-viewport chrome">
      <div ref={shellRef} className="popover-shell">
        {needsSetup ? (
          <>
            <div className="pop-topbar">
              <div className="pop-agent-track">
                <span className="pop-agent-btn active" style={{ cursor: "default" }}>
                  <HumaBirdMark size={14} />
                  <span className="pop-agent-btn-label">{tr.appName}</span>
                </span>
              </div>
              <div className="pop-util-track">
                <button
                  type="button"
                  className="pop-util-btn pop-util-trigger"
                  title={tr.popover.moreMenuTip}
                  aria-label={tr.popover.moreMenuTip}
                  onClick={() => setUtilMenuOpen((v) => !v)}
                >
                  <IconMoreHorizontal size={15} />
                </button>
              </div>
            </div>

            <div className="pop-card pop-setup-card">
              <HumaIsometricIllustration width={128} height={92} />
              <h2 className="pop-setup-title">{tr.popover.setupTitle}</h2>
              <p className="pop-setup-desc">{tr.popover.setupDesc}</p>
              <button
                type="button"
                className="pop-btn-primary"
                style={{ marginTop: 4 }}
                onClick={() => void openMainWindow("overview")}
              >
                {tr.popover.setupAction}
              </button>
            </div>

            <div className="pop-footer">
              <button
                type="button"
                className="pop-btn-tonal"
                onClick={() => void quitApp()}
              >
                {tr.popover.menuQuit}
              </button>
              <button
                type="button"
                className="pop-btn-primary"
                onClick={() => void openMainWindow("overview")}
              >
                {tr.popover.openHumaBtn}
              </button>
            </div>
          </>
        ) : (
          <>
            {/* Row 1: Top Agent Switcher Pill Bar + Quick Sync & Overflow Menu */}
            <div className="pop-topbar">
              <div className="pop-agent-track" role="tablist" aria-label={tr.sessions.filterByAgent}>
                <button
                  type="button"
                  role="tab"
                  aria-selected={selectedHarness === "all"}
                  className={`pop-agent-btn ${selectedHarness === "all" ? "active" : ""}`}
                  title={tr.sessions.allAgents}
                  onClick={() => {
                    setSelectedHarness("all");
                    setMoreAgentsOpen(false);
                  }}
                >
                  <HumaBirdMark size={15} />
                  {selectedHarness === "all" && (
                    <span className="pop-agent-btn-label">{tr.popover.allAgents}</span>
                  )}
                </button>

                {inlineAgents.map((agent) => {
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
                      onClick={() => {
                        setSelectedHarness(agent.harness);
                        setMoreAgentsOpen(false);
                      }}
                    >
                      <AgentIcon
                        harness={agent.harness}
                        variant="bare"
                        size={15}
                        inheritColor
                      />
                      {active && <span className="pop-agent-btn-label">{label}</span>}
                    </button>
                  );
                })}

                {overflowAgents.length > 0 && (
                  <button
                    type="button"
                    className="pop-agent-btn pop-more-count pop-more-trigger tabular"
                    title={tr.popover.moreAgents}
                    aria-label={tr.popover.moreAgents}
                    aria-expanded={moreAgentsOpen}
                    onClick={() => {
                      setUtilMenuOpen(false);
                      setMoreAgentsOpen((v) => !v);
                    }}
                  >
                    +{overflowAgents.length}
                  </button>
                )}
              </div>

              <div className="pop-util-track">
                <button
                  type="button"
                  className="pop-util-btn"
                  title={tr.popover.syncNowTip}
                  aria-label={tr.popover.syncNowTip}
                  disabled={syncing}
                  onClick={() => void handleQuickSync()}
                >
                  <IconSync size={14} className={syncing ? "spin" : undefined} />
                </button>
                <button
                  type="button"
                  className="pop-util-btn pop-util-trigger"
                  title={tr.popover.moreMenuTip}
                  aria-label={tr.popover.moreMenuTip}
                  aria-expanded={utilMenuOpen}
                  onClick={() => {
                    setMoreAgentsOpen(false);
                    setUtilMenuOpen((v) => !v);
                  }}
                >
                  <IconMoreHorizontal size={15} />
                </button>
              </div>
            </div>

            {/* Row 2: Hero Metric + Delicate Hairline Isometric Wireframe */}
            <div className="pop-hero">
              <div className="pop-hero-left">
                <div className="pop-hero-label truncate">{heroLabel}</div>
                <div className="pop-hero-value tabular">{heroValue}</div>
                <div className="pop-hero-sub">
                  <span className="pop-ratio-pill tabular">
                    <span
                      className="pop-ratio-pill-fill"
                      style={{ width: `${Math.min(100, Math.max(0, heroPct))}%` }}
                    />
                    <span className="pop-ratio-pill-text">{heroPct}%</span>
                  </span>
                  <span className="pop-hero-context tabular">
                    {selectedHarness === "all" ? (
                      totalPending > 0 ? (
                        tr.popover.pendingSuffix(totalPending)
                      ) : (
                        tr.popover.allSyncedNote
                      )
                    ) : (
                      tr.popover.ofTotal(totalSessions)
                    )}
                  </span>
                </div>
              </div>
              <HumaIsometricIllustration width={118} height={84} />
            </div>

            {/* Row 3: Activity Trend Bento Card */}
            <div className="pop-card">
              <div className="pop-chart-head">
                <span className="pop-card-label">
                  {activityMode === "day" ? tr.popover.todaySoFar : tr.popover.thisWeek}
                </span>
                <div className="pop-seg-pill" role="group" aria-label="Activity range">
                  <button
                    type="button"
                    className={`pop-seg-btn ${activityMode === "day" ? "active" : ""}`}
                    onClick={() => setActivityMode("day")}
                  >
                    {tr.popover.day}
                  </button>
                  <button
                    type="button"
                    className={`pop-seg-btn ${activityMode === "week" ? "active" : ""}`}
                    onClick={() => setActivityMode("week")}
                  >
                    {tr.popover.week}
                  </button>
                </div>
              </div>
              <ActivityTrendChart series={activitySeries} tr={tr} compact />
            </div>

            {/* Row 4: 2-Column Interactive Bento Cards (Cloud Quota + Daemon Sync) */}
            <div className="pop-pair-grid">
              <button
                type="button"
                className="pop-mini-card"
                onClick={() => void openMainWindow("remotes")}
              >
                <div className="pop-mini-head">
                  <span className="pop-card-label">{tr.popover.quotaTitle}</span>
                  <QuotaDonutRing
                    percent={quotaSummary?.displayPercent ?? null}
                    tone={quotaSummary?.tone}
                    size={26}
                    strokeWidth={3.6}
                  />
                </div>
                <div className="pop-mini-value tabular truncate">{quotaDisplayValue}</div>
                <div className="pop-mini-sub tabular" title={quotaSubText}>
                  {quotaSubText}
                </div>
              </button>

              <button
                type="button"
                className="pop-mini-card"
                disabled={daemonBusy}
                onClick={() => void handleToggleSyncCard()}
              >
                <div className="pop-mini-head">
                  <span className="pop-card-label">{tr.popover.syncTitle}</span>
                  <span className="pop-live-chip">
                    <span className={`pop-live-dot ${syncDotClass}`} />
                    <span>{syncBadgeLabel}</span>
                  </span>
                </div>
                <div className="pop-mini-value truncate">{syncBigState}</div>
                <div className="pop-mini-sub tabular" title={syncSubText}>
                  {syncSubText}
                </div>
              </button>
            </div>

            {/* Row 5: 4-Column Stat Strip Card */}
            <div className="pop-card pop-stat-strip tabular">
              <div className="pop-stat-cell">
                <span className="pop-stat-label">{tr.popover.statProjects}</span>
                <span className="pop-stat-value">{status?.totalProjects ?? sessionsData?.projects.length ?? 0}</span>
              </div>
              <div className="pop-stat-cell">
                <span className="pop-stat-label">{tr.popover.statSessions}</span>
                <span className="pop-stat-value">{totalSessions}</span>
              </div>
              <div className="pop-stat-cell">
                <span className="pop-stat-label">{tr.popover.statCommits}</span>
                <span className="pop-stat-value">{commits.length}</span>
              </div>
              <div className="pop-stat-cell">
                <span className="pop-stat-label">{tr.popover.statPending}</span>
                <span className={`pop-stat-value ${totalPending > 0 ? "warn" : ""}`}>
                  {totalPending}
                </span>
              </div>
            </div>

            {/* Row 6: Footer Action Pills */}
            <div className="pop-footer">
              <button
                type="button"
                className="pop-btn-tonal"
                onClick={() => void openMainWindow("history")}
              >
                {tr.popover.historyBtn}
              </button>
              <button
                type="button"
                className="pop-btn-primary"
                onClick={() =>
                  void openMainWindow(
                    selectedHarness === "all" ? "overview" : "sessions",
                    selectedHarness === "all" ? undefined : selectedHarness,
                  )
                }
              >
                {tr.popover.openHumaBtn}
              </button>
            </div>
          </>
        )}

        {/* Overflow Installed Agents Popover Dropdown */}
        {moreAgentsOpen && overflowAgents.length > 0 && (
          <div className="pop-float-menu align-left" role="menu">
            {overflowAgents.map((agent) => {
              const label = agent.displayName || getHarnessMeta(agent.harness).displayName;
              const count = sessionCountsByHarness[agent.harness] ?? 0;
              const active = selectedHarness === agent.harness;
              return (
                <button
                  key={agent.harness}
                  type="button"
                  role="menuitem"
                  className={`pop-menu-item ${active ? "selected" : ""}`}
                  onClick={() => {
                    setSelectedHarness(agent.harness);
                    setMoreAgentsOpen(false);
                  }}
                >
                  <span className="pop-menu-item-main">
                    <AgentIcon harness={agent.harness} variant="bare" size={14} inheritColor />
                    <span className="truncate">{label}</span>
                  </span>
                  <span className="tabular" style={{ fontSize: 11, color: "var(--muted)" }}>
                    {active ? <IconCheck size={12} /> : count}
                  </span>
                </button>
              );
            })}
          </div>
        )}

        {/* Top-Right Utility Dropdown Menu */}
        {utilMenuOpen && (
          <div className="pop-float-menu align-right" role="menu">
            <button
              type="button"
              role="menuitem"
              className="pop-menu-item"
              onClick={() => {
                setUtilMenuOpen(false);
                void openMainWindow("settings");
              }}
            >
              <span className="pop-menu-item-main">
                <IconSettings size={14} />
                <span>{tr.popover.menuSettings}</span>
              </span>
            </button>

            {!needsSetup && (
              <button
                type="button"
                role="menuitem"
                className="pop-menu-item"
                disabled={daemonBusy}
                onClick={() => {
                  setUtilMenuOpen(false);
                  void handleToggleSyncCard();
                }}
              >
                <span className="pop-menu-item-main">
                  {isRunning && !isPaused ? <IconPause size={13} /> : <IconPlay size={13} />}
                  <span>
                    {!isRunning
                      ? tr.popover.menuStart
                      : isPaused
                        ? tr.popover.menuResume
                        : tr.popover.menuPause}
                  </span>
                </span>
              </button>
            )}

            <button
              type="button"
              role="menuitem"
              className="pop-menu-item"
              onClick={() => void handleCheckUpdates()}
            >
              <span className="pop-menu-item-main">
                <IconArrowUp size={13} />
                <span>{tr.popover.menuCheckUpdates}</span>
              </span>
              {hasUpdate && (
                <span
                  className="pop-live-dot terracotta"
                  aria-label="Update available"
                />
              )}
            </button>

            <div className="pop-menu-sep" role="separator" />

            <button
              type="button"
              role="menuitem"
              className="pop-menu-item danger"
              onClick={() => {
                setUtilMenuOpen(false);
                void quitApp();
              }}
            >
              <span className="pop-menu-item-main">
                <IconPower size={13} />
                <span>{tr.popover.menuQuit}</span>
              </span>
            </button>
          </div>
        )}
      </div>
    </div>
  );
}
