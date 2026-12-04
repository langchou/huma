import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { AgentIcon } from "../components/AgentIcon.tsx";
import {
  ActivityTrendChart,
  HumaIsometricIllustration,
  QuotaDonutRing,
} from "../components/EditorialVisuals.tsx";
import {
  IconArrowUpRight,
  IconBranch,
  IconCamera,
  IconChevronDown,
  IconChevronRight,
  IconChevronUp,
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
import { buildActivitySeries, type ActivityMode } from "../lib/activity.ts";
import {
  filterConnectedAgents,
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
  fetchRemoteQuotaCached,
  formatQuotaBytes,
  getQuotaMeterSummary,
  invalidateCachedRemoteQuota,
  isQuotaSupportedRemote,
  resolveOverviewQuotaDisplay,
  type OverviewProviderIconKind,
} from "../lib/quota-helpers.ts";
import type {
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

interface OverviewViewProps {
  bootstrap: AppBootstrap | null;
  status: StatusReport | null;
  config: HumaConfig | null;
  daemon: DaemonStatusReport | null;
  harnesses: DetectedHarnessInfo[];
  remotes: ConfiguredRemote[];
  defaultRemoteQuota: RemoteQuotaReport | null;
  commits: GitLogEntry[];
  sessionCountsByHarness: Record<string, number>;
  totalSessionsCount: number;
  syncedSessionsCount?: number;
  locale: Locale;
  tr: TranslationBundle;
  busy: {
    initializing: boolean;
    syncing: boolean;
    snapshotting: boolean;
    daemonOp: boolean;
  };
  onInitHuma: () => void;
  onSnapshotNow: () => void;
  onSyncNow: () => void;
  onTogglePauseDaemon: () => void;
  onToggleRunDaemon: () => void;
  onNavigateRemotes: () => void;
  onNavigateHistory: () => void;
  onNavigateAgents: () => void;
  onOpenAgentSessions: (harness: HarnessType) => void;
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
  sessionCountsByHarness,
  totalSessionsCount,
  syncedSessionsCount,
  locale,
  tr,
  busy,
  onInitHuma,
  onSnapshotNow,
  onSyncNow,
  onTogglePauseDaemon,
  onToggleRunDaemon,
  onNavigateRemotes,
  onNavigateHistory,
  onNavigateAgents,
  onOpenAgentSessions,
  onJumpToCommit,
}: OverviewViewProps) {
  const [activityMode, setActivityMode] = useState<ActivityMode>("day");
  const [agentsExpanded, setAgentsExpanded] = useState(false);
  const [liveQuotaOverride, setLiveQuotaOverride] = useState<RemoteQuotaReport | null>(null);
  const prevLastUploadAtRef = useRef<string | null | undefined>(undefined);

  const isPaused = Boolean(daemon?.state?.paused || daemon?.state?.phase === "paused");
  const isRunning = Boolean(daemon?.running);
  const isError = Boolean(daemon?.state?.phase === "error" || daemon?.state?.lastError);
  const isUploading =
    busy.syncing ||
    daemon?.state?.phase === "uploading" ||
    daemon?.state?.phase === "snapshotting";
  const idleSeconds = daemon?.state?.idleSeconds ?? config?.idleSeconds ?? 45;
  const pendingCommits = daemon?.state?.pendingUploadCommits ?? 0;
  const pendingUploadSessions = daemon?.state?.pendingUploadSessions ?? 0;
  const lastUploadText = daemon?.state?.lastUploadAt
    ? formatRelativeTime(daemon.state.lastUploadAt, locale)
    : tr.daemon.never;

  const defaultRemote =
    remotes.find((r) => r.isDefault) ??
    (config?.defaultRemote ? remotes.find((r) => r.name === config.defaultRemote) : undefined) ??
    remotes[0] ??
    null;

  const syncCoverage = useMemo(
    () =>
      computeHonestSyncCoverage({
        scopedTotal: totalSessionsCount,
        scopedLocallySynced: syncedSessionsCount ?? totalSessionsCount,
        isAllScope: true,
        hasCloudRemote: Boolean(defaultRemote),
        pendingUploadCommits: pendingCommits,
        pendingUploadSessions,
      }),
    [totalSessionsCount, syncedSessionsCount, defaultRemote, pendingCommits, pendingUploadSessions],
  );
  const syncedCount = syncCoverage.syncedCount;
  const syncedPct = totalSessionsCount > 0 ? syncCoverage.percent : 0;

  // Clear local override whenever the parent supplies a fresh report for the default remote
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
      : isPaused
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
    : isUploading
      ? tr.popover.stateSyncing
      : isPaused
        ? tr.popover.statePaused
        : tr.popover.stateAuto;

  const connectedAgents = useMemo(() => {
    const active = filterConnectedAgents(harnesses, sessionCountsByHarness);
    return [...active].sort(
      (a, b) => (sessionCountsByHarness[b.harness] ?? 0) - (sessionCountsByHarness[a.harness] ?? 0),
    );
  }, [harnesses, sessionCountsByHarness]);

  const { visibleAgents, collapsedAgents } = useMemo(
    () => splitOverviewAgents(connectedAgents, sessionCountsByHarness, 6),
    [connectedAgents, sessionCountsByHarness],
  );

  const displayedAgents = agentsExpanded
    ? [...visibleAgents, ...collapsedAgents]
    : visibleAgents;

  const activitySeries = useMemo(
    () => buildActivitySeries(commits, activityMode, Date.now(), locale),
    [commits, activityMode, locale],
  );

  const cleanDaemonError = daemon?.state?.lastError
    ? stripAnsi(daemon.state.lastError).trim()
    : "";

  const currentBranch = status?.branch ?? config?.defaultBranch ?? "main";

  return (
    <div className="page-scroll">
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

        {/* Row 1: Editorial Bento Hero + Paired Cloud Quota & Daemon Sync Cards */}
        <div className="overview-hero-grid">
          <div className="bento-hero-card">
            <div className="bento-hero-copy">
              <div className="bento-hero-label">{tr.popover.syncedSessions}</div>
              <div className="bento-hero-num tabular">{syncedCount}</div>
              <div className="bento-hero-meta tabular">
                <span className="bento-ratio-pill">
                  <span
                    className="bento-ratio-fill"
                    style={{ width: `${Math.min(100, Math.max(0, syncedPct))}%` }}
                  />
                  <span className="bento-ratio-text">{syncedPct}%</span>
                </span>
                <span style={{ fontSize: 12.5, color: "var(--muted)" }}>
                  {totalSessionsCount === 0
                    ? tr.popover.noSessionsYet
                    : syncCoverage.hasCloudPending
                      ? pendingUploadSessions > 0
                        ? tr.popover.pendingUploadSessionsCount(syncCoverage.cloudPendingSessions)
                        : tr.popover.pendingUploadItemsCount(syncCoverage.pendingUploadCommits)
                      : syncCoverage.localPendingSessions > 0
                        ? tr.popover.pendingSuffix(syncCoverage.localPendingSessions)
                        : tr.popover.allSyncedNote}
                </span>
                <span className="tag-chip mono">{currentBranch}</span>
              </div>
              <div className="bento-hero-actions">
                <button
                  type="button"
                  className="btn btn-sm btn-primary chrome"
                  onClick={onSyncNow}
                  disabled={busy.syncing}
                >
                  <IconSync size={12} className={busy.syncing ? "spin" : undefined} />
                  <span>{busy.syncing ? tr.top.syncing : tr.top.syncNow}</span>
                </button>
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
            <HumaIsometricIllustration width={144} height={102} />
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

            {/* Daemon Sync Bento Card */}
            <div className="bento-kpi-card" style={{ cursor: "default" }}>
              <div className="bento-kpi-head">
                <span className="bento-kpi-label truncate">{tr.popover.syncTitle}</span>
                <span className="bento-live-pill">
                  <span
                    className={`status-dot ${
                      syncDotTone === "error" ? "amber" : syncDotTone
                    } ${isUploading ? "pulse" : ""}`}
                    style={syncDotTone === "error" ? { background: "var(--red)" } : undefined}
                  />
                  <span>{syncLiveLabel}</span>
                </span>
              </div>
              <div className="bento-kpi-value truncate">{syncHeadline}</div>
              <div className="bento-kpi-foot">
                <div
                  className="bento-kpi-sub tabular truncate"
                  title={cleanDaemonError || undefined}
                  style={cleanDaemonError ? { color: "var(--red)" } : undefined}
                >
                  {cleanDaemonError
                    ? cleanDaemonError
                    : `${lastUploadText} · ${idleSeconds}s`}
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

        {/* Row 2: Activity Trend Bento Card (Real Commit Timestamps) */}
        <div className="bento-chart-card">
          <div className="bento-chart-header">
            <span className="bento-chart-title">
              {activityMode === "day" ? tr.popover.todaySoFar : tr.popover.thisWeek}
            </span>
            <div className="segmented chrome" role="group" aria-label="Activity range">
              <button
                type="button"
                className={`seg-btn ${activityMode === "day" ? "active" : ""}`}
                onClick={() => setActivityMode("day")}
              >
                {tr.popover.day}
              </button>
              <button
                type="button"
                className={`seg-btn ${activityMode === "week" ? "active" : ""}`}
                onClick={() => setActivityMode("week")}
              >
                {tr.popover.week}
              </button>
            </div>
          </div>
          <ActivityTrendChart series={activitySeries} tr={tr} />
        </div>

        {/* Row 3: 4-Column Metric Strip Card */}
        <div className="bento-card">
          <div className="stats-strip">
            <div className="stat-cell">
              <div className="stat-label">{tr.overview.statsProjects}</div>
              <div className="stat-value tabular">{status?.totalProjects ?? 0}</div>
            </div>
            <div className="stat-cell">
              <div className="stat-label">{tr.overview.statsSessions}</div>
              <div className="stat-value tabular">{totalSessionsCount}</div>
            </div>
            <div className="stat-cell">
              <div className="stat-label">{tr.overview.statsCommits}</div>
              <div className="stat-value tabular">{commits.length}</div>
            </div>
            <div className="stat-cell">
              <div className="stat-label">{tr.overview.statsBranch}</div>
              <div className="stat-value branch mono truncate">{currentBranch}</div>
            </div>
          </div>
        </div>

        {/* Row 4: Two-Column Detected Agents & Recent Activity Bento Lists */}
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
                    const pathTip = agent.dataDir
                      ? shortenHomePath(agent.dataDir, bootstrap?.humaHome)
                      : undefined;
                    return (
                      <button
                        key={agent.harness}
                        type="button"
                        className="list-row list-row-btn agent-row-compact"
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
              <h2 className="section-label">{tr.overview.recentHeading}</h2>
              <button type="button" className="btn-link chrome" onClick={onNavigateHistory}>
                {tr.overview.viewAllHistory}
              </button>
            </div>
            <div className="list">
              {commits.length === 0 ? (
                <div className="empty-state">
                  <div className="empty-state-desc">{tr.overview.noCommits}</div>
                </div>
              ) : (
                commits.slice(0, 6).map((c) => {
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
