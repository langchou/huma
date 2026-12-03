import { AgentIcon } from "../components/AgentIcon.tsx";
import { getDaemonIndicator } from "../components/Sidebar.tsx";
import {
  IconArrowUpRight,
  IconCamera,
  IconLock,
  IconRemotes,
  IconSync,
  IconX,
} from "../components/Icons.tsx";
import { filterDetectedAgents, shortenHomePath } from "../lib/agent-icons-data.ts";
import {
  formatRelativeTime,
  getHarnessMeta,
  type TranslationBundle,
} from "../lib/i18n.ts";
import { stripAnsi } from "../lib/ipc.ts";
import { getQuotaMeterSummary } from "../lib/quota-helpers.ts";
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
  onOpenAgentSessions: (harness: HarnessType) => void;
  onJumpToCommit: (sha: string) => void;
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
  onOpenAgentSessions,
  onJumpToCommit,
}: OverviewViewProps) {
  const indicator = getDaemonIndicator(daemon, tr);
  const isPaused = Boolean(daemon?.state?.paused || daemon?.state?.phase === "paused");
  const isRunning = Boolean(daemon?.running);
  const idleSeconds = daemon?.state?.idleSeconds ?? config?.idleSeconds ?? 45;
  const pendingCommits = daemon?.state?.pendingUploadCommits ?? 0;
  const lastUploadText = daemon?.state?.lastUploadAt
    ? formatRelativeTime(daemon.state.lastUploadAt, locale)
    : tr.daemon.never;

  const defaultRemote =
    remotes.find((r) => r.isDefault) ??
    (config?.defaultRemote ? remotes.find((r) => r.name === config.defaultRemote) : undefined) ??
    remotes[0] ??
    null;

  const activeQuotaSummary =
    defaultRemote &&
    defaultRemoteQuota &&
    defaultRemoteQuota.supported &&
    defaultRemoteQuota.remoteName === defaultRemote.name
      ? getQuotaMeterSummary(defaultRemoteQuota)
      : null;

  const visibleAgents = filterDetectedAgents(harnesses, sessionCountsByHarness);
  const cleanDaemonError = daemon?.state?.lastError
    ? stripAnsi(daemon.state.lastError).trim()
    : "";

  return (
    <div className="page-scroll">
      <div className="page-wrap">
        {bootstrap && !bootstrap.initialized && (
          <div className="onboarding-banner">
            <div style={{ minWidth: 0 }}>
              <div style={{ fontWeight: 600, fontSize: 13.5 }}>{tr.onboarding.title}</div>
              <div style={{ fontSize: 12, color: "var(--fg-2)", marginTop: 2 }}>
                {tr.onboarding.desc}
              </div>
            </div>
            <button
              type="button"
              className="btn btn-primary"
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
              onClick={onSnapshotNow}
              disabled={busy.snapshotting}
            >
              <IconCamera size={13} />
              <span>{tr.daemon.snapshotNow}</span>
            </button>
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
              className="btn btn-primary chrome"
              onClick={onSyncNow}
              disabled={busy.syncing}
            >
              <IconSync size={13} className={busy.syncing ? "spin" : undefined} />
              <span>{busy.syncing ? tr.top.syncing : tr.top.syncNow}</span>
            </button>
          </div>
        </div>

        {/* Unified Daemon & Repo Operational Surface (single Magpie grouped list, zero nested cards) */}
        <div className="list">
          <div className="list-row" style={{ padding: "12px 14px" }}>
            <div style={{ display: "flex", alignItems: "center", gap: 11, minWidth: 0 }}>
              {indicator.tone === "error" ? (
                <span className="status-err-mark" aria-label="Error">
                  <IconX size={9} />
                </span>
              ) : (
                <span
                  className={`status-dot ${indicator.tone} ${indicator.pulse ? "pulse" : ""}`}
                />
              )}
              <div style={{ minWidth: 0 }}>
                <div style={{ fontSize: 13.5, fontWeight: 560 }}>{indicator.text}</div>
                <div
                  className="tabular"
                  style={{ fontSize: 11.5, color: "var(--muted)", marginTop: 2 }}
                >
                  {tr.daemon.lastUpload}: {lastUploadText} · {tr.daemon.idleHint(idleSeconds)}
                  {pendingCommits > 0 && (
                    <span style={{ color: "var(--amber)", marginLeft: 6 }}>
                      · {pendingCommits} {tr.daemon.pendingCommits}
                    </span>
                  )}
                  {cleanDaemonError && (
                    <span style={{ color: "var(--red)", marginLeft: 6 }}>
                      · {cleanDaemonError}
                    </span>
                  )}
                </div>
              </div>
            </div>
            <button
              type="button"
              className="btn btn-sm chrome"
              onClick={onToggleRunDaemon}
              disabled={busy.daemonOp}
            >
              {isRunning ? tr.daemon.stop : tr.daemon.start}
            </button>
          </div>

          {/* 4-cell Repo Stats Strip */}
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
              <div className="stat-value branch mono truncate">
                {status?.branch ?? config?.defaultBranch ?? "main"}
              </div>
            </div>
          </div>

          {/* Active Default Destination Row */}
          <div className="list-row" style={{ flexWrap: "wrap" }}>
            <div style={{ display: "flex", alignItems: "center", gap: 9, minWidth: 0, flex: 1 }}>
              <span style={{ color: "var(--muted)", display: "inline-flex" }}>
                <IconRemotes size={15} />
              </span>
              <div style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: "4px 8px", minWidth: 0 }}>
                <span style={{ fontSize: 12, color: "var(--muted)" }}>{tr.overview.activeDest}</span>
                {defaultRemote ? (
                  <>
                    <span style={{ fontSize: 12.5, fontWeight: 580 }}>{defaultRemote.name}</span>
                    <span
                      className="mono selectable truncate"
                      style={{ fontSize: 12, color: "var(--muted)", maxWidth: 340 }}
                    >
                      {defaultRemote.url}
                    </span>
                  </>
                ) : (
                  <span style={{ fontSize: 12, color: "var(--muted)" }}>{tr.daemon.noRemote}</span>
                )}
              </div>
            </div>

            <div style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: 6 }}>
              {activeQuotaSummary && (
                <button
                  type="button"
                  className={`pill quota-pill-btn mono tabular chrome ${
                    activeQuotaSummary.tone === "danger"
                      ? "pill-red"
                      : activeQuotaSummary.tone === "warn"
                        ? "pill-amber"
                        : ""
                  }`}
                  title={tr.quota.overviewPillTitle}
                  onClick={onNavigateRemotes}
                >
                  {activeQuotaSummary.compactLabel}
                </button>
              )}
              {defaultRemote?.hasEncryptionPassphrase && (
                <span className="pill pill-green">
                  <IconLock size={11} />
                  <span>{tr.overview.e2eeOn}</span>
                </span>
              )}
              {defaultRemote && defaultRemote.kind !== "git" && (
                <span className="pill">{tr.overview.compressionOn}</span>
              )}
              <button
                type="button"
                className="btn-link chrome"
                onClick={onNavigateRemotes}
              >
                {defaultRemote ? tr.overview.configureDest : tr.overview.mountFirst}
              </button>
            </div>
          </div>
        </div>

        {/* Two-Column Operational Lists */}
        <div className="overview-grid">
          <section>
            <div className="section-bar">
              <h2 className="section-label tabular">
                {tr.overview.agentsHeading} ({visibleAgents.length})
              </h2>
              <span className="section-hint">{tr.overview.agentsSub}</span>
            </div>
            <div className="list">
              {visibleAgents.length === 0 ? (
                <div className="empty-state">
                  <div className="empty-state-title">{tr.overview.noDetectedAgentsTitle}</div>
                  <div className="empty-state-desc">{tr.overview.noDetectedAgentsDesc}</div>
                </div>
              ) : (
                visibleAgents.map((agent) => {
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
                      <div style={{ display: "flex", alignItems: "center", gap: 10, minWidth: 0 }}>
                        <AgentIcon harness={agent.harness} variant="badge" />
                        <span
                          className="truncate"
                          style={{ fontSize: 13, fontWeight: 540, color: "var(--fg)" }}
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
                        <span style={{ fontSize: 12, fontWeight: 520, color: "var(--fg-2)" }}>
                          {count} {tr.overview.sessionsUnit}
                        </span>
                        <span style={{ color: "var(--muted)", display: "inline-flex" }}>
                          <IconArrowUpRight size={13} />
                        </span>
                      </div>
                    </button>
                  );
                })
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
                          style={{ fontSize: 13, fontWeight: 480, marginTop: 4 }}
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
