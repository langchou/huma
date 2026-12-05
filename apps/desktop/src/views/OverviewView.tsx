import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { AgentIcon } from "../components/AgentIcon.tsx";
import { AgentSelect } from "../components/AgentSelect.tsx";
import { QuotaDonutRing } from "../components/EditorialVisuals.tsx";
import {
  HumaBirdMark,
  IconArrowUpRight,
  IconBranch,
  IconCamera,
  IconChevronDown,
  IconChevronRight,
  IconChevronUp,
  IconCloudDownload,
  IconCloudflare,
  IconEnterpriseServer,
  IconGoogleDrive,
  IconLocalFolderColor,
  IconLock,
  IconOssCloud,
  IconRclone,
  IconS3Bucket,
  IconSync,
  IconWebDavNas,
} from "../components/Icons.tsx";
import {
  filterCommitsByHarness,
  formatCompactCount,
  synthesizeFallbackHeatmap,
  type HeatmapMode,
} from "../lib/activity.ts";
import {
  filterConnectedAgents,
  filterDetectedAgents,
  shortenHomePath,
  splitOverviewAgents,
} from "../lib/agent-icons-data.ts";
import {
  formatRelativeTime,
  getHarnessMeta,
  type TranslationBundle,
} from "../lib/i18n.ts";
import { humaApi, stripAnsi, subscribeEvent } from "../lib/ipc.ts";
import {
  computeHonestSyncCoverage,
  computePullProgressPercent,
  fetchRemoteQuotaCached,
  formatOverviewPullStripText,
  formatPopoverPullSummary,
  formatQuotaBytes,
  getQuotaMeterSummary,
  invalidateCachedRemoteQuota,
  isDaemonPulling,
  isDaemonUploading,
  isQuotaSupportedRemote,
  resolveOverviewQuotaDisplay,
  resolvePopoverHeroMetric,
  type OverviewProviderIconKind,
} from "../lib/quota-helpers.ts";
import { countDistinctRemoteDevices } from "../lib/session-helpers.ts";
import type {
  ActivityHeatmapReport,
  AppBootstrap,
  ConfiguredRemote,
  DaemonStatusReport,
  DetectedHarnessInfo,
  GitLogEntry,
  HarnessType,
  HumaConfig,
  Locale,
  RemoteQuotaReport,
  StatusReport,
} from "../lib/types.ts";
import { ActivityHeatmap } from "../popover/ActivityHeatmap.tsx";
import { ActivityHistogram } from "../popover/ActivityHistogram.tsx";
import type { UnifiedSessionRow } from "./SessionsView.tsx";

const HEATMAP_WINDOW_DAYS = 182;

interface OverviewViewProps {
  bootstrap: AppBootstrap | null;
  status: StatusReport | null;
  config: HumaConfig | null;
  daemon: DaemonStatusReport | null;
  harnesses: DetectedHarnessInfo[];
  remotes: ConfiguredRemote[];
  defaultRemoteQuota: RemoteQuotaReport | null;
  commits: GitLogEntry[];
  sessions?: ReadonlyArray<UnifiedSessionRow>;
  sessionCountsByHarness: Record<string, number>;
  totalSessionsCount: number;
  syncedSessionsCount?: number;
  refreshToken?: number;
  locale: Locale;
  tr: TranslationBundle;
  busy: {
    initializing: boolean;
    syncing: boolean;
    pulling?: boolean;
    snapshotting: boolean;
    daemonOp: boolean;
  };
  onInitHuma: () => void;
  onSnapshotNow: () => void;
  onSyncNow: () => void;
  onPullNow?: () => void;
  onTogglePauseDaemon: () => void;
  onToggleRunDaemon: () => void;
  onNavigateRemotes: () => void;
  onNavigateHistory: () => void;
  onNavigateAgents: () => void;
  onOpenAgentSessions: (harness: HarnessType) => void;
  onOpenRemoteSessions?: (harness?: HarnessType | "all") => void;
  onJumpToCommit: (sha: string) => void;
}

function renderOverviewProviderIcon(icon: OverviewProviderIconKind, size = 11) {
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

export function OverviewView({
  bootstrap,
  status,
  config,
  daemon,
  harnesses,
  remotes,
  defaultRemoteQuota,
  commits,
  sessions = [],
  sessionCountsByHarness,
  totalSessionsCount,
  syncedSessionsCount,
  refreshToken = 0,
  locale,
  tr,
  busy,
  onInitHuma,
  onSnapshotNow,
  onSyncNow,
  onPullNow,
  onTogglePauseDaemon,
  onToggleRunDaemon,
  onNavigateRemotes,
  onNavigateHistory,
  onNavigateAgents,
  onOpenAgentSessions,
  onOpenRemoteSessions,
  onJumpToCommit,
}: OverviewViewProps) {
  const [selectedHarness, setSelectedHarness] = useState<HarnessType | "all">("all");
  const [heatmapMode, setHeatmapMode] = useState<HeatmapMode>("daily");
  const [heatmapReport, setHeatmapReport] = useState<ActivityHeatmapReport | null>(null);
  const [agentsExpanded, setAgentsExpanded] = useState(false);
  const [liveQuotaOverride, setLiveQuotaOverride] = useState<RemoteQuotaReport | null>(null);

  const prevLastUploadAtRef = useRef<string | null | undefined>(undefined);
  const heatmapSeqRef = useRef(0);
  const heatmapCacheRef = useRef<Map<string, ActivityHeatmapReport>>(new Map());
  const selectedHarnessRef = useRef<HarnessType | "all">("all");
  selectedHarnessRef.current = selectedHarness;

  const isPaused = Boolean(daemon?.state?.paused || daemon?.state?.phase === "paused");
  const isRunning = Boolean(daemon?.running);
  const cleanDaemonError = daemon?.state?.lastError
    ? stripAnsi(daemon.state.lastError).trim()
    : "";
  const isError = Boolean(daemon?.state?.phase === "error" || cleanDaemonError);
  const pullProgress = daemon?.state?.pullProgress ?? null;
  const uploadProgress = daemon?.state?.uploadProgress ?? null;
  const isPulling = Boolean(busy.pulling) || isDaemonPulling(daemon?.state);
  const isUploading = !isPulling && (busy.syncing || isDaemonUploading(daemon?.state));
  const idleSeconds = daemon?.state?.idleSeconds ?? config?.idleSeconds ?? 45;
  const pendingCommits = daemon?.state?.pendingUploadCommits ?? 0;
  const pendingUploadSessions = daemon?.state?.pendingUploadSessions ?? 0;
  const lastUploadText = daemon?.state?.lastUploadAt
    ? formatRelativeTime(daemon.state.lastUploadAt, locale)
    : tr.daemon.never;
  const lastPullText = daemon?.state?.lastPullAt
    ? formatRelativeTime(daemon.state.lastPullAt, locale)
    : tr.daemon.neverPulled;

  const defaultRemote =
    remotes.find((r) => r.isDefault) ??
    (config?.defaultRemote ? remotes.find((r) => r.name === config.defaultRemote) : undefined) ??
    remotes[0] ??
    null;

  // Connected / detected agents pool (same priority order as menubar Tray Popover)
  const connectedAgents = useMemo(() => {
    const active = filterConnectedAgents(harnesses, sessionCountsByHarness);
    return [...active].sort(
      (a, b) => (sessionCountsByHarness[b.harness] ?? 0) - (sessionCountsByHarness[a.harness] ?? 0),
    );
  }, [harnesses, sessionCountsByHarness]);

  const filterAgents = useMemo(() => {
    if (connectedAgents.length > 0) return connectedAgents;
    const detected = filterDetectedAgents(harnesses, sessionCountsByHarness);
    return [...detected].sort(
      (a, b) => (sessionCountsByHarness[b.harness] ?? 0) - (sessionCountsByHarness[a.harness] ?? 0),
    );
  }, [connectedAgents, harnesses, sessionCountsByHarness]);

  // Per-harness SWR heatmap loader (matches TrayPopoverApp 0ms instant switching)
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

  // Revalidate active harness heatmap on mount and whenever underlying data refreshes
  useEffect(() => {
    void fetchHeatmap(selectedHarnessRef.current);
  }, [
    fetchHeatmap,
    refreshToken,
    daemon?.state?.lastUploadAt,
    daemon?.state?.lastPullAt,
    commits.length,
  ]);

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

  // Reset selectedHarness back to "all" if agent is disconnected & removed from pool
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
    return synthesizeFallbackHeatmap(sessions, selectedHarness, HEATMAP_WINDOW_DAYS);
  }, [heatmapReport, sessions, selectedHarness]);

  // Clear local quota override whenever parent supplies a fresh report for the default remote
  useEffect(() => {
    setLiveQuotaOverride(null);
  }, [defaultRemote?.name, defaultRemoteQuota?.measuredAt]);

  const refreshDefaultQuotaSilently = useCallback(async (remote: ConfiguredRemote | null) => {
    if (!remote || !isQuotaSupportedRemote(remote)) return;
    invalidateCachedRemoteQuota(remote.name);
    try {
      const { report } = await fetchRemoteQuotaCached(
        remote.name,
        (name, opts) => humaApi.getRemoteQuota(name, opts),
        { forceRefresh: true },
      );
      setLiveQuotaOverride(report);
    } catch {
      // Keep existing displayed quota intact without flicker
    }
  }, []);

  // Subscribe to backend `quota:invalidated` events so Overview updates without flicker
  useEffect(() => {
    let active = true;
    let unlisten: (() => void) | null = null;
    void subscribeEvent("quota:invalidated", (payload) => {
      if (!active || !defaultRemote) return;
      if (payload?.remoteName && payload.remoteName !== defaultRemote.name) return;
      void refreshDefaultQuotaSilently(defaultRemote);
    }).then((fn) => {
      if (!active) {
        fn();
      } else {
        unlisten = fn;
      }
    });
    return () => {
      active = false;
      unlisten?.();
    };
  }, [defaultRemote, refreshDefaultQuotaSilently]);

  // Also refresh cached quota cleanly whenever `daemon.state.lastUploadAt` advances
  useEffect(() => {
    const nextUploadAt = daemon?.state?.lastUploadAt ?? null;
    if (prevLastUploadAtRef.current === undefined) {
      prevLastUploadAtRef.current = nextUploadAt;
      return;
    }
    if (nextUploadAt && nextUploadAt !== prevLastUploadAtRef.current) {
      prevLastUploadAtRef.current = nextUploadAt;
      void refreshDefaultQuotaSilently(defaultRemote);
    }
  }, [daemon?.state?.lastUploadAt, defaultRemote, refreshDefaultQuotaSilently]);

  const effectiveDefaultQuota =
    liveQuotaOverride && defaultRemote && liveQuotaOverride.remoteName === defaultRemote.name
      ? liveQuotaOverride
      : defaultRemoteQuota;

  const activeQuotaSummary =
    defaultRemote &&
    effectiveDefaultQuota &&
    effectiveDefaultQuota.supported &&
    effectiveDefaultQuota.remoteName === defaultRemote.name
      ? getQuotaMeterSummary(effectiveDefaultQuota)
      : null;

  const quotaDisplay = resolveOverviewQuotaDisplay(
    defaultRemote,
    effectiveDefaultQuota,
    activeQuotaSummary,
    tr,
  );

  // Scoped sessions & honest monotonic hero sync coverage (shared with TrayPopoverApp)
  const scopedSessions = useMemo(
    () =>
      selectedHarness === "all"
        ? sessions
        : sessions.filter((s) => s.harness === selectedHarness),
    [sessions, selectedHarness],
  );

  const scopedTotal =
    selectedHarness === "all"
      ? totalSessionsCount
      : sessions.length > 0
        ? scopedSessions.length
        : (sessionCountsByHarness[selectedHarness] ?? 0);

  const scopedLocallySynced = useMemo(() => {
    if (selectedHarness === "all") {
      return syncedSessionsCount ?? totalSessionsCount;
    }
    if (sessions.length > 0) {
      return scopedSessions.filter((s) => s.state === "synced").length;
    }
    return sessionCountsByHarness[selectedHarness] ?? 0;
  }, [
    selectedHarness,
    syncedSessionsCount,
    totalSessionsCount,
    sessions.length,
    scopedSessions,
    sessionCountsByHarness,
  ]);

  const scopedRemoteSessionsCount = useMemo(
    () => scopedSessions.filter((s) => s.isCrossDevice).length,
    [scopedSessions],
  );
  const remoteSessionsCount =
    selectedHarness === "all"
      ? Math.max(daemon?.state?.remoteSessionsCount ?? 0, scopedRemoteSessionsCount)
      : scopedRemoteSessionsCount;
  const remoteDevicesCount = useMemo(
    () =>
      Math.max(
        selectedHarness === "all" ? (daemon?.state?.remoteDevicesCount ?? 0) : 0,
        countDistinctRemoteDevices(scopedSessions),
      ),
    [selectedHarness, daemon?.state?.remoteDevicesCount, scopedSessions],
  );
  const pullPct = computePullProgressPercent(pullProgress);
  const pullStripText = formatOverviewPullStripText(pullProgress, tr);

  const syncCoverage = useMemo(
    () =>
      computeHonestSyncCoverage({
        scopedTotal,
        scopedLocallySynced,
        isAllScope: selectedHarness === "all",
        hasCloudRemote: Boolean(defaultRemote),
        pendingUploadCommits: pendingCommits,
        pendingUploadSessions,
      }),
    [
      scopedTotal,
      scopedLocallySynced,
      selectedHarness,
      defaultRemote,
      pendingCommits,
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
          isPulling,
          isError,
          uploadProgress,
          pullProgress,
          pendingUploadSessions,
          remoteSessionsCount,
          quotaSummary: activeQuotaSummary,
          quotaSubtitle: quotaDisplay.subtitle,
        },
        tr,
      ),
    [
      syncCoverage,
      scopedTotal,
      selectedHarness,
      isUploading,
      isPulling,
      isError,
      uploadProgress,
      pullProgress,
      pendingUploadSessions,
      remoteSessionsCount,
      activeQuotaSummary,
      quotaDisplay.subtitle,
      tr,
    ],
  );

  const quotaHeadline = (() => {
    if (!defaultRemote) return tr.popover.quotaLocal;
    if (!activeQuotaSummary) {
      return isQuotaSupportedRemote(defaultRemote) ? "—" : tr.popover.quotaLocal;
    }
    if (activeQuotaSummary.displayPercent !== null) {
      const pct = activeQuotaSummary.displayPercent;
      return pct >= 10 || pct === 0 ? `${Math.round(pct)}%` : `${pct.toFixed(1)}%`;
    }
    return formatQuotaBytes(effectiveDefaultQuota?.totalUsedBytes ?? 0);
  })();

  const syncDotTone = !isRunning
    ? "muted"
    : isError
      ? "error"
      : isPulling
        ? "pull"
        : isPaused || syncCoverage.hasCloudPending || isUploading
          ? "amber"
          : "green";
  const syncLiveLabel = !isRunning
    ? tr.popover.offBadge
    : isError
      ? tr.popover.errorBadge
      : isPaused
        ? tr.popover.pausedBadge
        : tr.popover.liveBadge;
  const syncHeadline = !isRunning
    ? tr.popover.stateStopped
    : isPulling
      ? tr.popover.statePulling
      : isUploading
        ? tr.popover.stateSyncing
        : isPaused
          ? tr.popover.statePaused
          : tr.popover.stateAuto;

  const daemonSubLine = cleanDaemonError
    ? cleanDaemonError
    : isPulling
      ? formatPopoverPullSummary(pullProgress, tr)
      : isUploading && uploadProgress && uploadProgress.totalObjects > 0
        ? tr.popover.daemonUploading(uploadProgress.completedObjects, uploadProgress.totalObjects)
        : daemon?.state?.lastPullAt
          ? tr.overview.pullAndUploadMeta(lastPullText, lastUploadText)
          : `${lastUploadText} · ${idleSeconds}s`;

  const daemonSubTooltip = cleanDaemonError
    ? cleanDaemonError
    : isPulling
      ? pullStripText
      : `${tr.daemon.lastPull}: ${lastPullText} · ${tr.daemon.lastUpload}: ${lastUploadText} · ${tr.daemon.idleHint(idleSeconds)}`;

  const { visibleAgents, collapsedAgents } = useMemo(
    () => splitOverviewAgents(connectedAgents, sessionCountsByHarness, 6),
    [connectedAgents, sessionCountsByHarness],
  );

  const displayedAgents = agentsExpanded
    ? [...visibleAgents, ...collapsedAgents]
    : visibleAgents;

  const slugToHarness = useMemo(() => {
    const map = new Map<string, HarnessType>();
    for (const s of sessions) {
      map.set(s.slug, s.harness);
      map.set(s.key, s.harness);
    }
    return map;
  }, [sessions]);

  const scopedCommits = useMemo(
    () => filterCommitsByHarness(commits, selectedHarness, slugToHarness),
    [commits, selectedHarness, slugToHarness],
  );

  const currentBranch = status?.branch ?? config?.defaultBranch ?? "main";
  const projectsCount = status?.totalProjects ?? 0;

  return (
    <div className="page-scroll overview-surface">
      <div className="page-wrap">
        {bootstrap && !bootstrap.initialized && (
          <div className="onboarding-banner">
            <div style={{ minWidth: 0 }}>
              <div style={{ fontWeight: 620, fontSize: 13.5 }}>{tr.onboarding.title}</div>
              <div style={{ fontSize: 12, color: "var(--muted)", marginTop: 2 }}>
                {tr.onboarding.desc}
              </div>
            </div>
            <button
              type="button"
              className="btn btn-primary chrome"
              onClick={onInitHuma}
              disabled={busy.initializing}
            >
              {busy.initializing ? tr.onboarding.initializing : tr.onboarding.action}
            </button>
          </div>
        )}

        <div className="page-header">
          <h1 className="page-title">{tr.overview.title}</h1>
          <div style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: 8 }}>
            <button
              type="button"
              className="btn chrome"
              onClick={onTogglePauseDaemon}
              disabled={busy.daemonOp || !isRunning}
            >
              <span>{isPaused ? tr.daemon.resume : tr.daemon.pause}</span>
            </button>
            <button
              type="button"
              className="btn chrome"
              onClick={onNavigateRemotes}
            >
              <span>{defaultRemote ? tr.overview.configureDest : tr.overview.mountFirst}</span>
            </button>
          </div>
        </div>

        {/* Unified Searchable Agent Scope Selector (matches Popover & SessionsView) */}
        {filterAgents.length > 0 && (
          <div className="ov-agent-bar">
            <div className="ov-agent-controls">
              <AgentSelect
                searchable
                className="ov-agent-select"
                value={selectedHarness}
                agents={filterAgents}
                countsByAgent={sessionCountsByHarness}
                totalCount={sessions.length}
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
                  selectedHarness === "all"
                    ? tr.sessions.agentCountBadge(filterAgents.length)
                    : undefined
                }
                maxHeight={266}
                onChange={handleSelectHarness}
              />

              {selectedHarness !== "all" && (
                <button
                  type="button"
                  className="ov-agent-reset-btn chrome"
                  title={tr.sessions.allAgents}
                  onClick={() => handleSelectHarness("all")}
                >
                  <span className="huma-inline-mark huma-inline-mark-xs" aria-hidden="true">
                    <HumaBirdMark size={11} />
                  </span>
                  <span>{tr.popover.overviewTab}</span>
                </button>
              )}
            </div>

            {selectedHarness !== "all" && (
              <button
                type="button"
                className="btn-link ov-scope-sessions-link chrome"
                onClick={() => onOpenAgentSessions(selectedHarness)}
              >
                <span>{tr.agents.viewSessions}</span>
                <IconArrowUpRight size={12} />
              </button>
            )}
          </div>
        )}

        {/* Row 1: Unified Hero Sync Coverage + Paired Cloud Quota & Auto-Sync Cards */}
        <div className="overview-hero-grid">
          <div className="bento-hero-card ov-hero-card">
            <div className="ov-hero-head">
              <div className="ov-scope-ident">
                <span className="ov-scope-icon" aria-hidden="true">
                  {selectedHarness === "all" ? (
                    <HumaBirdMark size={14} />
                  ) : (
                    <AgentIcon harness={selectedHarness} variant="bare" size={15} />
                  )}
                </span>
                <span className="ov-scope-title truncate" title={scopeTitle}>
                  {scopeTitle}
                </span>
                <span className="tag-chip mono">{currentBranch}</span>
              </div>

              <div className="ov-hero-head-meta tabular">
                <span>
                  {projectsCount} {tr.overview.statsProjects}
                </span>
                <span aria-hidden="true">·</span>
                <span>
                  {scopedCommits.length} {tr.overview.statsCommits}
                </span>
              </div>
            </div>

            <div className="ov-metric-block">
              <div className="ov-metric-meta-row">
                <span className="ov-metric-label truncate">{heroMetric.label}</span>
                <span
                  className="ov-metric-meta tabular truncate"
                  title={quotaDisplay.subtitleTooltip || heroMetric.rightMeta}
                >
                  {heroMetric.rightMeta}
                </span>
              </div>

              <div className="ov-metric-value-row">
                <div className="ov-metric-pct-group">
                  <span className="ov-metric-pct tabular">{heroMetric.percentText}</span>
                  <span className="ov-metric-status">{heroMetric.statusText}</span>
                </div>
                <span className="ov-metric-baseline tabular truncate">
                  {heroMetric.baselineNote}
                </span>
              </div>

              <div className="ov-progress-track" aria-hidden="true">
                <span
                  className={`ov-progress-fill tone-${heroMetric.tone}`}
                  style={{ width: `${Math.min(100, Math.max(0, heroMetric.barPercent))}%` }}
                />
              </div>
            </div>

            {isPulling ? (
              <div className="ov-pull-strip" role="status" aria-live="polite">
                <div className="ov-pull-strip-head">
                  <span className="ov-pull-strip-copy truncate" title={pullStripText}>
                    <IconCloudDownload size={13} className="ov-pull-strip-icon" />
                    <span className="tabular truncate">{pullStripText}</span>
                  </span>
                  {pullPct !== null && (
                    <span className="ov-pull-strip-pct mono tabular">{pullPct}%</span>
                  )}
                </div>
                <div className="ov-pull-progress-track" aria-hidden="true">
                  <span
                    className={`ov-pull-progress-fill ${pullPct === null ? "indeterminate" : ""}`}
                    style={pullPct !== null ? { width: `${pullPct}%` } : undefined}
                  />
                </div>
              </div>
            ) : (
              <div className="ov-bidi-row">
                {remoteSessionsCount > 0 ? (
                  <button
                    type="button"
                    className="ov-remote-sessions-link chrome"
                    title={
                      remoteDevicesCount > 0
                        ? tr.overview.remoteSessionsDevicesTip(
                            remoteSessionsCount,
                            remoteDevicesCount,
                          )
                        : tr.overview.remoteSessionsLink(remoteSessionsCount)
                    }
                    onClick={() => onOpenRemoteSessions?.(selectedHarness)}
                  >
                    <IconCloudDownload size={12} />
                    <span className="tabular truncate">
                      {tr.overview.remoteSessionsLink(remoteSessionsCount)}
                    </span>
                    <IconArrowUpRight size={11} />
                  </button>
                ) : defaultRemote ? (
                  <span className="ov-bidi-empty truncate">
                    <IconCloudDownload size={12} />
                    <span className="truncate">{tr.overview.noRemoteSessionsYet}</span>
                  </span>
                ) : (
                  <span />
                )}

                <span
                  className="ov-bidi-timestamps tabular truncate"
                  title={`${tr.daemon.lastPull}: ${lastPullText} · ${tr.daemon.lastUpload}: ${lastUploadText}`}
                >
                  <span>
                    {tr.daemon.lastPull} {lastPullText}
                  </span>
                  <span aria-hidden="true">·</span>
                  <span>
                    {tr.daemon.lastUpload} {lastUploadText}
                  </span>
                </span>
              </div>
            )}

            <div className="ov-hero-footer">
              <div className="ov-kpi-strip tabular">
                <div className="ov-kpi-cell">
                  <span className="ov-kpi-label truncate">{tr.popover.kpiTurns1d}</span>
                  <span className="ov-kpi-value">
                    {formatCompactCount(effectiveHeatmap.todayTurns)}
                  </span>
                </div>
                <div className="ov-kpi-cell">
                  <span className="ov-kpi-label truncate">{tr.popover.kpiSessions30d}</span>
                  <span className="ov-kpi-value">
                    {formatCompactCount(effectiveHeatmap.last30dSessions)}
                  </span>
                </div>
                <div className="ov-kpi-cell">
                  <span className="ov-kpi-label truncate">{tr.popover.kpiTotalTurns}</span>
                  <span className="ov-kpi-value">
                    {formatCompactCount(effectiveHeatmap.totalTurns)}
                  </span>
                </div>
              </div>

              <div className="ov-hero-actions">
                <button
                  type="button"
                  className="btn btn-sm btn-primary chrome"
                  onClick={onSyncNow}
                  disabled={busy.syncing || Boolean(busy.pulling)}
                >
                  <IconSync size={12} className={busy.syncing || isUploading ? "spin" : undefined} />
                  <span>{busy.syncing ? tr.top.syncing : tr.top.syncNow}</span>
                </button>
                {onPullNow && defaultRemote && (
                  <button
                    type="button"
                    className="btn btn-sm chrome"
                    onClick={onPullNow}
                    disabled={Boolean(busy.pulling) || busy.syncing || isPulling}
                  >
                    {busy.pulling || isPulling ? (
                      <IconSync size={12} className="spin" />
                    ) : (
                      <IconCloudDownload size={12} />
                    )}
                    <span>
                      {busy.pulling || isPulling
                        ? tr.daemon.pullingCloudBtn
                        : tr.daemon.pullCloudBtn}
                    </span>
                  </button>
                )}
                <button
                  type="button"
                  className="btn btn-sm chrome"
                  onClick={onSnapshotNow}
                  disabled={busy.snapshotting}
                >
                  <IconCamera size={12} />
                  <span>{tr.daemon.snapshotNow}</span>
                </button>
              </div>
            </div>
          </div>

          <div className="bento-side-pair">
            {/* Cloud Quota Bento Card */}
            <button
              type="button"
              className="bento-kpi-card chrome"
              onClick={onNavigateRemotes}
              title={quotaDisplay.providerBadge?.tooltip ?? quotaDisplay.subtitleTooltip}
            >
              <div className="bento-kpi-head">
                <span className="bento-kpi-label truncate">{tr.popover.quotaTitle}</span>
                <QuotaDonutRing
                  percent={activeQuotaSummary?.displayPercent ?? null}
                  tone={activeQuotaSummary?.tone}
                  size={30}
                  strokeWidth={3.8}
                />
              </div>
              <div className="bento-kpi-value tabular truncate">{quotaHeadline}</div>
              <div className="bento-kpi-foot">
                <div
                  className="bento-kpi-sub tabular truncate"
                  title={quotaDisplay.subtitleTooltip}
                >
                  {quotaDisplay.subtitle}
                </div>
                <div className="bento-kpi-pills">
                  {quotaDisplay.providerBadge && (
                    <span className="pill tabular" title={quotaDisplay.providerBadge.tooltip}>
                      {renderOverviewProviderIcon(quotaDisplay.providerBadge.icon, 11)}
                      <span className="truncate">{quotaDisplay.providerBadge.label}</span>
                    </span>
                  )}
                  {(defaultRemote?.hasEncryptionPassphrase ||
                    defaultRemote?.encTier === "enterprise-kms") && (
                    <span
                      className="pill pill-green"
                      title={
                        defaultRemote.encTier === "enterprise-kms"
                          ? tr.remotes.encTierEnterpriseKms
                          : tr.overview.e2eeOn
                      }
                    >
                      <IconLock size={10} />
                      <span className="truncate">
                        {defaultRemote.encTier === "enterprise-kms"
                          ? tr.remotes.encTierEnterpriseKms
                          : tr.overview.e2eeOn}
                      </span>
                    </span>
                  )}
                  {!defaultRemote && (
                    <span className="pill">
                      <span className="truncate">{tr.overview.mountFirst}</span>
                    </span>
                  )}
                </div>
              </div>
            </button>

            {/* Daemon Auto-Sync Bento Card */}
            <div className="bento-kpi-card" style={{ cursor: "default" }}>
              <div className="bento-kpi-head">
                <span className="bento-kpi-label truncate">{tr.popover.syncTitle}</span>
                <span className="bento-live-pill">
                  <span
                    className={`status-dot ${
                      syncDotTone === "error"
                        ? "amber"
                        : syncDotTone === "pull"
                          ? "pull"
                          : syncDotTone
                    } ${isPulling || isUploading ? "pulse" : ""}`}
                    style={syncDotTone === "error" ? { background: "var(--red)" } : undefined}
                  />
                  <span>{syncLiveLabel}</span>
                </span>
              </div>
              <div className="bento-kpi-value truncate">{syncHeadline}</div>
              <div className="bento-kpi-foot">
                <div
                  className="bento-kpi-sub tabular truncate"
                  title={daemonSubTooltip}
                  style={cleanDaemonError ? { color: "var(--red)" } : undefined}
                >
                  {daemonSubLine}
                </div>
                <div className="bento-kpi-pills">
                  <button
                    type="button"
                    className="btn btn-sm chrome"
                    style={{ height: 24, padding: "0 11px", fontSize: 11.5 }}
                    onClick={onToggleRunDaemon}
                    disabled={busy.daemonOp}
                  >
                    {isRunning ? tr.daemon.stop : tr.daemon.start}
                  </button>
                </div>
              </div>
            </div>
          </div>
        </div>

        {/* Row 2: Unified Activity Insights — 30d/24h Histogram + 182-Day 7x26 Heatmap */}
        <div className="bento-chart-card ov-activity-card">
          <div className="ov-activity-grid">
            <div className="ov-activity-pane-bars">
              <ActivityHistogram
                className="ov-histogram"
                days={effectiveHeatmap.days}
                last30dTurns={effectiveHeatmap.last30dTurns}
                todayTurns={effectiveHeatmap.todayTurns}
                tr={tr}
                barCount={24}
                barMaxHeight={96}
                minBarHeight={8}
                zeroBarHeight={4}
              />
            </div>

            <div className="ov-activity-pane-heatmap">
              <ActivityHeatmap
                className="ov-heatmap"
                days={effectiveHeatmap.days}
                mode={heatmapMode}
                onModeChange={setHeatmapMode}
                locale={locale}
                tr={tr}
              />
            </div>
          </div>
        </div>

        {/* Row 3: Two-Column Connected Agents & Recent Snapshots Bento Lists */}
        <div className="overview-grid">
          <section>
            <div className="section-bar">
              <h2 className="section-label tabular">
                {tr.agents.overviewConnectedHeading} ({connectedAgents.length})
              </h2>
              <button type="button" className="btn-link chrome" onClick={onNavigateAgents}>
                <span>{tr.agents.manageLink}</span>
                <IconChevronRight size={12} />
              </button>
            </div>
            <div className="list">
              {connectedAgents.length === 0 ? (
                <div className="empty-state">
                  <div className="empty-state-title">{tr.agents.overviewEmptyConnectedTitle}</div>
                  <div className="empty-state-desc">{tr.agents.overviewEmptyConnectedDesc}</div>
                  <button
                    type="button"
                    className="btn btn-sm btn-primary chrome"
                    style={{ marginTop: 8 }}
                    onClick={onNavigateAgents}
                  >
                    {tr.agents.chooseAgentsBtn}
                  </button>
                </div>
              ) : (
                <>
                  {displayedAgents.map((agent) => {
                    const vis = getHarnessMeta(agent.harness);
                    const count = sessionCountsByHarness[agent.harness] ?? 0;
                    const isScoped = selectedHarness === agent.harness;
                    const pathTip = agent.dataDir
                      ? shortenHomePath(agent.dataDir, bootstrap?.humaHome)
                      : undefined;
                    return (
                      <button
                        key={agent.harness}
                        type="button"
                        className={`list-row list-row-btn agent-row-compact${isScoped ? " is-scoped" : ""}`}
                        title={pathTip}
                        onClick={() => onOpenAgentSessions(agent.harness)}
                      >
                        <div style={{ display: "flex", alignItems: "center", gap: 11, minWidth: 0 }}>
                          <AgentIcon harness={agent.harness} variant="badge" size={20} />
                          <span
                            className="truncate"
                            style={{ fontSize: 13, fontWeight: 560, color: "var(--fg)" }}
                          >
                            {agent.displayName || vis.displayName}
                          </span>
                        </div>

                        <div
                          className="tabular"
                          style={{
                            display: "inline-flex",
                            alignItems: "center",
                            gap: 8,
                            flexShrink: 0,
                          }}
                        >
                          <span
                            style={{
                              fontSize: 12,
                              fontWeight: 540,
                              color: count > 0 ? "var(--fg-2)" : "var(--muted)",
                            }}
                          >
                            {count}{" "}
                            {locale === "en" && count === 1 ? "session" : tr.overview.sessionsUnit}
                          </span>
                          <span style={{ color: "var(--muted)", display: "inline-flex" }}>
                            <IconArrowUpRight size={13} />
                          </span>
                        </div>
                      </button>
                    );
                  })}

                  {collapsedAgents.length > 0 && (
                    <button
                      type="button"
                      className="list-row list-row-btn disclosure-row overview-agents-toggle chrome"
                      aria-expanded={agentsExpanded}
                      onClick={() => setAgentsExpanded((prev) => !prev)}
                    >
                      <span className="tabular truncate">
                        {agentsExpanded
                          ? tr.agents.overviewCollapseLessUsed
                          : tr.agents.overviewShowLessUsed(collapsedAgents.length)}
                      </span>
                      <span className="overview-agents-toggle-icon" aria-hidden="true">
                        {agentsExpanded ? <IconChevronUp size={12} /> : <IconChevronDown size={12} />}
                      </span>
                    </button>
                  )}
                </>
              )}
            </div>
          </section>

          <section>
            <div className="section-bar">
              <div style={{ display: "inline-flex", alignItems: "center", gap: 7, minWidth: 0 }}>
                <h2 className="section-label truncate">{tr.overview.recentHeading}</h2>
                {selectedHarness !== "all" && (
                  <span className="tag-chip truncate" style={{ fontSize: 11, padding: "1px 7px" }}>
                    {scopeTitle}
                  </span>
                )}
              </div>
              <button type="button" className="btn-link chrome" onClick={onNavigateHistory}>
                {tr.overview.viewAllHistory}
              </button>
            </div>
            <div className="list">
              {scopedCommits.length === 0 ? (
                <div className="empty-state">
                  <div className="empty-state-desc">
                    {selectedHarness === "all" ? tr.overview.noCommits : tr.history.noCommits}
                  </div>
                </div>
              ) : (
                scopedCommits.slice(0, 6).map((c) => {
                  const isMerge = c.parents.length > 1;
                  const device = c.trailers["Huma-Device"] || c.authorName;
                  return (
                    <button
                      key={c.sha}
                      type="button"
                      className="list-row list-row-btn"
                      style={{ alignItems: "flex-start" }}
                      onClick={() => onJumpToCommit(c.sha)}
                    >
                      <div style={{ minWidth: 0, flex: 1 }}>
                        <div
                          style={{
                            display: "flex",
                            flexWrap: "wrap",
                            alignItems: "center",
                            gap: 6,
                          }}
                        >
                          <span className="tag-chip mono tabular">{c.shortSha}</span>
                          {isMerge && <span className="pill pill-accent">Merge</span>}
                          <span style={{ fontSize: 11.5, color: "var(--muted)" }}>{device}</span>
                        </div>
                        <div
                          className="truncate"
                          style={{ fontSize: 13, fontWeight: 500, marginTop: 4 }}
                        >
                          {c.subject}
                        </div>
                      </div>
                      <span
                        className="tabular"
                        style={{
                          fontSize: 11.5,
                          color: "var(--muted)",
                          flexShrink: 0,
                          paddingTop: 2,
                        }}
                      >
                        {formatRelativeTime(c.authoredAt, locale)}
                      </span>
                    </button>
                  );
                })
              )}
            </div>
          </section>
        </div>
      </div>
    </div>
  );
}
