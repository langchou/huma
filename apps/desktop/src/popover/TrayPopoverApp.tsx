import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { AgentIcon } from "../components/AgentIcon.tsx";
import {
  ActivityTrendChart,
  HumaIsometricIllustration,
  QuotaDonutRing,
} from "../components/EditorialVisuals.tsx";
import {
  HumaBirdMark,
  IconAlert,
  IconArrowUp,
  IconCheck,
  IconGoogleDrive,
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
import { filterConnectedAgents } from "../lib/agent-icons-data.ts";
import { getHarnessMeta, getTranslations } from "../lib/i18n.ts";
import { formatIpcError, humaApi, stripAnsi, subscribeEvent } from "../lib/ipc.ts";
import {
  formatQuotaBytes,
  getQuotaMeterSummary,
  isGdriveRemote,
  isQuotaSupportedRemote,
  resolveGoogleDriveCapacity,
} from "../lib/quota-helpers.ts";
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
  const [ipcError, setIpcError] = useState<string | null>(null);

  const shellRef = useRef<HTMLDivElement | null>(null);
  const loadSeqRef = useRef(0);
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
    const seq = ++loadSeqRef.current;
    try {
      const boot = await humaApi.getAppBootstrap();
      if (loadSeqRef.current !== seq) return;
      setBootstrap(boot);
      setLocale(boot.locale);
      setIpcError(null);

      if (!boot.onboardingCompleted || !boot.initialized) {
        const tasks: Promise<unknown>[] = [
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
        ];
        await Promise.allSettled(tasks);
        return;
      }

      // Progressive non-blocking load using sub-20ms pure-Rust repo reader (`includeLive: false`).
      // NEVER spawns heavy live harness scans on popover open!
      const tasks: Promise<unknown>[] = [
        humaApi
          .getConfig()
          .then((cfg) => {
            if (loadSeqRef.current === seq) setConfig(cfg);
          })
          .catch(() => {}),
        humaApi
          .getStatus({ includeLive: false })
          .then((st) => {
            if (loadSeqRef.current === seq) setStatus(st);
          })
          .catch(() => {}),
        humaApi
          .detectHarnesses()
          .then((har) => {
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
          .gitLog({ limit: 200, all: true })
          .then((log) => {
            if (loadSeqRef.current === seq) setCommits(log.entries);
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
      ];

      await Promise.allSettled(tasks);
    } catch (err) {
      if (loadSeqRef.current === seq) {
        setIpcError(formatIpcError(err));
      }
    }
  }, [refreshQuotaAsync]);

  const refreshPopoverLiveInBackground = useCallback(() => {
    const seq = ++loadSeqRef.current;
    void humaApi
      .getStatus({ includeLive: true })
      .then((st) => {
        if (loadSeqRef.current === seq) setStatus(st);
      })
      .catch(() => {});
    void humaApi
      .listSessions({ includeLive: true })
      .then((sess) => {
        if (loadSeqRef.current === seq) setSessionsData(sess);
      })
      .catch(() => {});
  }, []);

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
        subscribeEvent("harnesses:changed", () => {
          if (!active) return;
          void humaApi
            .detectHarnesses()
            .then((res) => {
              if (active) setHarnesses(res.harnesses);
            })
            .catch(() => {});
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

  // Top switcher shows ONLY connected (`enabled === true`) agents, ranked by session count descending
  const connectedAgents = useMemo(() => {
    const active = filterConnectedAgents(harnesses, sessionCountsByHarness);
    return [...active].sort(
      (a, b) => (sessionCountsByHarness[b.harness] ?? 0) - (sessionCountsByHarness[a.harness] ?? 0),
    );
  }, [harnesses, sessionCountsByHarness]);

  // Reset selectedHarness back to "all" if the user disconnects the currently selected agent
  useEffect(() => {
    if (
      selectedHarness !== "all" &&
      !connectedAgents.some((agent) => agent.harness === selectedHarness)
    ) {
      setSelectedHarness("all");
    }
  }, [selectedHarness, connectedAgents]);

  // Keep selected agent visible in the top inline pills (max 4 inline + overflow dropdown)
  const { inlineAgents, overflowAgents } = useMemo(() => {
    const primary = connectedAgents.slice(0, MAX_INLINE_AGENTS);
    const rest = connectedAgents.slice(MAX_INLINE_AGENTS);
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
  }, [connectedAgents, selectedHarness]);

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
      : connectedAgents.find((a) => a.harness === selectedHarness) ?? null;
  const selectedAgentCount =
    selectedHarness === "all" ? syncedSessions : sessionCountsByHarness[selectedHarness] ?? 0;
  const heroLabel =
    selectedHarness === "all"
      ? tr.popover.syncedSessions
      : selectedAgentInfo?.displayName || getHarnessMeta(selectedHarness).displayName;
  const heroValue = selectedHarness === "all" ? syncedSessions : selectedAgentCount;
  const heroPct =
    selectedHarness === "all"
      ? totalSessions > 0
        ? Math.round((syncedSessions / totalSessions) * 100)
        : 0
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

  const isGdriveDefault = Boolean(defaultRemote && isGdriveRemote(defaultRemote));
  const activeFreeTier = quotaSummary && quotaReport?.freeTier ? quotaReport.freeTier : null;
  const gdriveCapacity =
    isGdriveDefault && quotaSummary ? resolveGoogleDriveCapacity(quotaReport) : null;
  const isGdriveFreeTier = Boolean(
    activeFreeTier?.provider === "google-drive" || gdriveCapacity?.isFreeTier,
  );
  const quotaCardLabel = isGdriveDefault
    ? gdriveCapacity?.unlimited
      ? tr.quota.gdriveUnlimitedBadge
      : gdriveCapacity?.isFreeTier
        ? tr.quota.gdriveFreeBadge
        : gdriveCapacity?.formattedTotal
          ? tr.quota.gdriveStorageBadge(gdriveCapacity.formattedTotal)
          : tr.quota.gdriveGenericBadge
    : tr.popover.quotaTitle;
  const quotaCardTitle = isGdriveDefault
    ? gdriveCapacity?.unlimited
      ? tr.quota.gdriveUnlimitedContext
      : gdriveCapacity?.isFreeTier && activeFreeTier
        ? tr.quota.gdriveFreeContext(activeFreeTier.usagePercent)
        : gdriveCapacity?.formattedTotal &&
            quotaSummary?.displayPercent !== null &&
            quotaSummary?.displayPercent !== undefined
          ? tr.quota.gdriveStorageContext(
              quotaSummary.displayPercent,
              gdriveCapacity.formattedTotal,
            )
          : tr.quota.gdriveGenericBadge
    : activeFreeTier
      ? tr.quota.r2FreeContext(activeFreeTier.usagePercent)
      : undefined;

  const quotaDisplayValue = (() => {
    if (!defaultRemote) return tr.popover.quotaLocal;
    if (!quotaSummary) {
      return isQuotaSupportedRemote(defaultRemote) ? "—" : tr.popover.quotaLocal;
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
      const usedShort = formatQuotaBytes(quotaReport.totalUsedBytes);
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
  const cleanDaemonError = daemon?.state?.lastError
    ? stripAnsi(daemon.state.lastError).trim()
    : "";
  const isError = Boolean(daemon?.state?.phase === "error" || cleanDaemonError);
  const isUploading =
    syncing ||
    daemon?.state?.phase === "uploading" ||
    daemon?.state?.phase === "snapshotting";
  const idleSeconds = daemon?.state?.idleSeconds ?? config?.idleSeconds ?? 45;
  const transportTag =
    defaultRemote?.encTier === "enterprise-kms"
      ? "KMS"
      : defaultRemote?.hasEncryptionPassphrase || defaultRemote?.encTier === "e2ee-passphrase"
        ? "E2EE"
        : "Zstd";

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
    : isError
      ? tr.popover.errorBadge
      : isUploading
        ? tr.popover.stateSyncing
        : isPaused
          ? tr.popover.statePaused
          : tr.popover.stateAuto;
  const syncSubText = !isRunning
    ? tr.popover.clickToStart
    : isError && cleanDaemonError
      ? cleanDaemonError
      : isPaused
        ? tr.popover.clickToResume
        : tr.popover.idleSub(idleSeconds, transportTag);

  const hasUpdate = Boolean(
    updateState &&
      (updateState.phase === "available" || updateState.phase === "readyToRestart"),
  );

  // Actions
  const handleQuickSync = async () => {
    if (syncing) return;
    setSyncing(true);
    setIpcError(null);
    try {
      await humaApi.daemonSyncNow();
      await loadPopoverData();
      refreshPopoverLiveInBackground();
    } catch (err) {
      setIpcError(formatIpcError(err));
    } finally {
      setSyncing(false);
    }
  };

  const handleToggleSyncCard = async () => {
    if (daemonBusy) return;
    setDaemonBusy(true);
    setIpcError(null);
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
    } catch (err) {
      setIpcError(formatIpcError(err));
    } finally {
      setDaemonBusy(false);
    }
  };

  // Non-blocking window handoff to Settings › Updates (mirrors tray.rs:ID_UPDATE)
  const handleCheckUpdates = () => {
    setUtilMenuOpen(false);
    void openMainWindow("settings", undefined, "updates", hasUpdate);
    void humaApi.updateCheck(true).catch(() => {});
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
                  <span className="huma-inline-mark huma-inline-mark-xs" aria-hidden="true">
                    <HumaBirdMark size={13} />
                  </span>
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
                  <span className="huma-inline-mark huma-inline-mark-xs" aria-hidden="true">
                    <HumaBirdMark size={13} />
                  </span>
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
                        size={16}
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

            {/* Inline IPC Error Banner (shown only on transient IPC failure) */}
            {ipcError && (
              <div className="pop-error-banner" role="alert">
                <span className="pop-error-copy truncate" title={ipcError}>
                  <IconAlert size={12} />
                  <span className="truncate">{ipcError}</span>
                </span>
                <button
                  type="button"
                  className="pop-error-retry"
                  onClick={() => void loadPopoverData()}
                >
                  {tr.popover.retryBtn}
                </button>
              </div>
            )}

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
                      totalSessions === 0 ? (
                        tr.popover.noSessionsYet
                      ) : totalPending > 0 ? (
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
                title={quotaCardTitle}
                onClick={() => void openMainWindow("remotes")}
              >
                <div className="pop-mini-head">
                  <span
                    className="pop-card-label"
                    style={{
                      display: "inline-flex",
                      alignItems: "center",
                      gap: 5,
                      minWidth: 0,
                    }}
                  >
                    {(isGdriveFreeTier || isGdriveDefault) && <IconGoogleDrive size={12} />}
                    <span className="truncate">{quotaCardLabel}</span>
                  </span>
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
                <div
                  className="pop-mini-sub tabular"
                  title={syncSubText}
                  style={isError ? { color: "var(--red)" } : undefined}
                >
                  {syncSubText}
                </div>
              </button>
            </div>

            {/* Row 5: 4-Column Stat Strip Card */}
            <div className="pop-card pop-stat-strip tabular">
              <div className="pop-stat-cell">
                <span className="pop-stat-label">{tr.popover.statProjects}</span>
                <span className="pop-stat-value">
                  {status?.totalProjects ?? sessionsData?.projects.length ?? 0}
                </span>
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

        {/* Overflow Connected Agents Popover Dropdown */}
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
                    <AgentIcon harness={agent.harness} variant="bare" size={15} inheritColor />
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
              onClick={handleCheckUpdates}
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
