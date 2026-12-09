import type { TranslationBundle } from "../lib/i18n.ts";
import { stripAnsi } from "../lib/ipc.ts";
import {
  computePullProgressPercent,
  formatQuotaBytes,
  getQuotaMeterSummary,
  isDaemonPulling,
  isDaemonUploading,
  resolveOverviewQuotaDisplay,
} from "../lib/quota-helpers.ts";
import type {
  ConfiguredRemote,
  DaemonStatusReport,
  NavView,
  RemoteQuotaReport,
} from "../lib/types.ts";
import {
  HumaBirdMark,
  IconAgents,
  IconAlert,
  IconCloud,
  IconCloudCheck,
  IconCloudUpload,
  IconOverview,
  IconPause,
  IconRadio,
  IconRemotes,
  IconSearch,
  IconSessions,
  IconSettings,
  IconSidebar,
  IconSync,
} from "./Icons.tsx";

interface SidebarProps {
  platform: "macos" | "windows" | "linux";
  nav: NavView;
  collapsed: boolean;
  connectedAgentsCount: number;
  sessionsCount: number;
  remotesCount: number;
  daemon: DaemonStatusReport | null;
  activeRemote: ConfiguredRemote | null;
  defaultRemote: string | null;
  defaultRemoteQuota: RemoteQuotaReport | null;
  syncing: boolean;
  pulling: boolean;
  tr: TranslationBundle;
  onSelectNav: (nav: NavView) => void;
  onToggleSidebar: () => void;
  onOpenSearch: () => void;
  onSyncNow: () => void;
}

export type DaemonIndicatorIcon =
  | "sync"
  | "check"
  | "cloud"
  | "pause"
  | "stopped"
  | "alert"
  | "pending";

export interface DaemonIndicator {
  tone: "green" | "amber" | "accent" | "muted" | "error";
  icon: DaemonIndicatorIcon;
  spinning: boolean;
  text: string;
  tooltip: string;
  progressPercent: number | null;
}

export function getDaemonIndicator(
  daemon: DaemonStatusReport | null,
  tr: TranslationBundle,
): DaemonIndicator {
  if (!daemon || !daemon.running) {
    return {
      tone: "muted",
      icon: "stopped",
      spinning: false,
      text: tr.daemon.stopped,
      tooltip: tr.daemon.stopped,
      progressPercent: null,
    };
  }
  const st = daemon.state;
  const cleanErr = st?.lastError ? stripAnsi(st.lastError).trim() : "";

  if (st?.phase === "error") {
    return {
      tone: "error",
      icon: "alert",
      spinning: false,
      text: tr.daemon.error,
      tooltip: cleanErr ? `${tr.daemon.error}: ${cleanErr}` : tr.daemon.error,
      progressPercent: null,
    };
  }
  if (st?.paused || st?.phase === "paused") {
    return {
      tone: "amber",
      icon: "pause",
      spinning: false,
      text: tr.daemon.paused,
      tooltip: tr.daemon.paused,
      progressPercent: null,
    };
  }
  if (st?.phase === "pulling" || st?.pullProgress) {
    const prog = st.pullProgress ?? null;
    const text =
      prog && prog.totalWaves > 0
        ? tr.daemon.pullingWaves(
            Math.min(prog.totalWaves, Math.max(1, prog.completedWaves || 1)),
            prog.totalWaves,
          )
        : prog && prog.totalObjects > 0
          ? tr.daemon.pullingObjects(
              Math.max(0, Math.min(prog.completedObjects, prog.totalObjects)),
              prog.totalObjects,
            )
          : tr.daemon.pulling;
    const tooltip = prog
      ? tr.daemon.pullProgressTooltip(
          formatQuotaBytes(prog.downloadedBytes),
          formatQuotaBytes(prog.totalBytes),
          prog.completedWaves,
          prog.totalWaves,
          prog.pulledSessions,
        )
      : tr.daemon.pulling;
    return {
      tone: "accent",
      icon: "sync",
      spinning: true,
      text,
      tooltip,
      progressPercent: computePullProgressPercent(prog),
    };
  }
  if (st?.phase === "uploading") {
    const prog = st.uploadProgress ?? null;
    if (prog && prog.totalObjects > 0) {
      const completed = Math.max(0, Math.min(prog.completedObjects, prog.totalObjects));
      const text = tr.daemon.uploadingProgress(completed, prog.totalObjects);
      const pctByBytes =
        prog.totalBytes > 0 && prog.completedBytes > 0
          ? (prog.completedBytes / prog.totalBytes) * 100
          : null;
      const pctByObjects = (completed / prog.totalObjects) * 100;
      const rawPct = pctByBytes ?? pctByObjects;
      const progressPercent = Math.min(100, Math.max(2, Math.round(rawPct)));
      const baseTip = tr.daemon.uploadProgressTooltip(
        formatQuotaBytes(prog.completedBytes),
        formatQuotaBytes(prog.totalBytes),
        prog.waveIndex,
        prog.totalWaves,
      );
      const tooltip = prog.detail ? `${baseTip} · ${prog.detail}` : baseTip;
      return {
        tone: "accent",
        icon: "sync",
        spinning: true,
        text,
        tooltip,
        progressPercent,
      };
    }
    const detail = prog?.detail ? stripAnsi(prog.detail).trim() : "";
    return {
      tone: "accent",
      icon: "sync",
      spinning: true,
      text: tr.daemon.uploading,
      tooltip: detail ? `${tr.daemon.uploading} (${detail})` : tr.daemon.uploading,
      progressPercent: null,
    };
  }
  if (st?.phase === "snapshotting") {
    return {
      tone: "accent",
      icon: "sync",
      spinning: true,
      text: tr.daemon.snapshotting,
      tooltip: tr.daemon.snapshotting,
      progressPercent: null,
    };
  }
  if (cleanErr) {
    return {
      tone: "error",
      icon: "alert",
      spinning: false,
      text: tr.daemon.error,
      tooltip: `${tr.daemon.error}: ${cleanErr}`,
      progressPercent: null,
    };
  }
  if (st && (st.pendingUpload || st.pendingUploadCommits > 0)) {
    const text =
      st.pendingUploadCommits > 0
        ? `${tr.daemon.waiting} (${st.pendingUploadCommits})`
        : tr.daemon.waiting;
    return {
      tone: "amber",
      icon: "pending",
      spinning: false,
      text,
      tooltip: text,
      progressPercent: null,
    };
  }
  if (st?.phase === "watching") {
    return {
      tone: "green",
      icon: "cloud",
      spinning: false,
      text: tr.daemon.watching,
      tooltip: tr.daemon.watching,
      progressPercent: null,
    };
  }
  return {
    tone: "green",
    icon: "check",
    spinning: false,
    text: tr.daemon.synced,
    tooltip: tr.daemon.synced,
    progressPercent: null,
  };
}

export function Sidebar({
  platform,
  nav,
  collapsed,
  connectedAgentsCount,
  sessionsCount,
  remotesCount,
  daemon,
  activeRemote,
  defaultRemote,
  defaultRemoteQuota,
  syncing,
  pulling,
  tr,
  onSelectNav,
  onToggleSidebar,
  onOpenSearch,
  onSyncNow,
}: SidebarProps) {
  const navItems: Array<{
    id: NavView;
    label: string;
    icon: React.ReactNode;
    badge?: number;
    isActive: boolean;
  }> = [
    {
      id: "overview",
      label: tr.nav.overview,
      icon: <IconOverview size={16} />,
      isActive: nav === "overview",
    },
    {
      id: "sessions",
      label: tr.nav.sessions,
      icon: <IconSessions size={16} />,
      badge: sessionsCount,
      isActive: nav === "sessions",
    },
    {
      id: "agents",
      label: tr.nav.agents,
      icon: <IconAgents size={16} />,
      badge: connectedAgentsCount,
      isActive: nav === "agents",
    },
    {
      id: "remotes",
      label: tr.nav.storageAndHistory,
      icon: <IconRemotes size={16} />,
      badge: remotesCount,
      isActive: nav === "remotes" || nav === "tailscale" || nav === "history",
    },
    {
      id: "settings",
      label: tr.nav.settings,
      icon: <IconSettings size={16} />,
      isActive: nav === "settings",
    },
  ];

  const indicator = getDaemonIndicator(daemon, tr);
  const daemonPulling = pulling || isDaemonPulling(daemon?.state);
  const daemonUploading = syncing || isDaemonUploading(daemon?.state);
  const isTransferring = daemonPulling || daemonUploading || indicator.spinning;

  const quotaSummary = defaultRemoteQuota
    ? getQuotaMeterSummary(defaultRemoteQuota)
    : null;
  const quotaDisplay = resolveOverviewQuotaDisplay(
    activeRemote,
    defaultRemoteQuota,
    quotaSummary,
    tr,
  );

  const remoteName = activeRemote?.name ?? defaultRemote;
  const anchorHeadline = remoteName
    ? `${indicator.text} · ${remoteName}`
    : indicator.text;
  const providerLabel =
    quotaDisplay.providerBadge?.label ??
    (activeRemote ? activeRemote.name : tr.transport.noRemoteTitle);
  const quotaReadout = quotaSummary
    ? quotaSummary.compactLabel
    : activeRemote
      ? ""
      : tr.transport.noRemoteSub;

  const dotTone =
    indicator.tone === "error"
      ? "error"
      : indicator.tone === "amber"
        ? "amber"
        : indicator.tone === "muted"
          ? "muted"
          : daemonPulling
            ? "pull"
            : "live";

  const barPercent =
    indicator.progressPercent !== null
      ? Math.min(100, Math.max(4, indicator.progressPercent))
      : quotaSummary?.displayPercent !== null && quotaSummary?.displayPercent !== undefined
        ? Math.min(100, Math.max(quotaSummary.barPercent, 0))
        : 0;

  const barTone =
    daemonPulling
      ? "pull"
      : quotaSummary?.tone === "danger"
        ? "danger"
        : quotaSummary?.tone === "warn"
          ? "warn"
          : "normal";

  const anchorTooltip = activeRemote
    ? `${anchorHeadline} — ${quotaDisplay.subtitleTooltip}`
    : indicator.tooltip;

  return (
    <aside
      className={`sidebar chrome ${collapsed ? "collapsed" : ""}`}
      aria-hidden={collapsed}
    >
      <div className="sidebar-top">
        <div
          className={`sidebar-head ${platform === "macos" ? "platform-macos" : ""}`}
          data-tauri-drag-region
        >
          <div className="sidebar-brand" data-tauri-drag-region>
            <span className="huma-inline-mark huma-inline-mark-md" aria-hidden="true">
              <HumaBirdMark size={22} />
            </span>
            <span className="sidebar-brand-wordmark">{tr.appName}</span>
          </div>

          <button
            type="button"
            className="icon-btn plain sidebar-collapse-btn"
            data-kubai-trigger
            onClick={onToggleSidebar}
            tabIndex={collapsed ? -1 : 0}
            title={`${tr.top.collapseSidebar} (⌘\\)`}
            aria-label={tr.top.collapseSidebar}
          >
            <IconSidebar size={16} />
          </button>
        </div>

        <div className="sidebar-search-wrap">
          <button
            type="button"
            className="sidebar-search-btn"
            data-kubai-trigger
            onClick={onOpenSearch}
            tabIndex={collapsed ? -1 : 0}
            aria-label={tr.top.searchAria}
            title={tr.top.searchAria}
          >
            <span className="sidebar-search-left">
              <IconSearch size={14} className="sidebar-search-icon" />
              <span className="truncate">{tr.top.searchShortPlaceholder}</span>
            </span>
            <kbd className="sidebar-search-kbd mono">{tr.top.searchShortcut}</kbd>
          </button>
        </div>

        <nav className="sidebar-nav" aria-label="Main navigation">
          {navItems.map((item) => (
            <button
              key={item.id}
              type="button"
              className={`nav-item ${item.isActive ? "active" : ""}`}
              data-kubai-trigger
              aria-current={item.isActive ? "page" : undefined}
              onClick={() => onSelectNav(item.id)}
              tabIndex={collapsed ? -1 : 0}
            >
              <span className="nav-item-left">
                <span className="nav-item-icon" aria-hidden="true">
                  {item.icon}
                </span>
                <span className="truncate">{item.label}</span>
              </span>
              {item.badge !== undefined && (
                <span className="nav-badge tabular">{item.badge}</span>
              )}
            </button>
          ))}
        </nav>
      </div>

      <div className="sidebar-foot">
        <div className="side-sync-anchor" title={anchorTooltip}>
          <div className="side-sync-head">
            <button
              type="button"
              className="side-sync-nav-btn"
              data-kubai-trigger
              onClick={() => onSelectNav("remotes")}
              tabIndex={collapsed ? -1 : 0}
            >
              <span
                className={`side-sync-icon tone-${dotTone}`}
                aria-hidden="true"
              >
                {indicator.icon === "sync" ? (
                  <IconSync size={13.5} className="spin" />
                ) : indicator.icon === "cloud" ? (
                  <IconRadio size={14} />
                ) : indicator.icon === "check" ? (
                  <IconCloudCheck size={14} />
                ) : indicator.icon === "pending" ? (
                  <IconCloudUpload size={14} />
                ) : indicator.icon === "pause" ? (
                  <IconPause size={13.5} />
                ) : indicator.icon === "alert" ? (
                  <IconAlert size={14} />
                ) : (
                  <IconCloud size={14} />
                )}
              </span>
              <span className="side-sync-title truncate">{anchorHeadline}</span>
            </button>

            <button
              type="button"
              className={`side-sync-trigger ${isTransferring ? "is-busy" : ""}`}
              data-kubai-trigger
              onClick={onSyncNow}
              disabled={isTransferring}
              tabIndex={collapsed ? -1 : 0}
              title={`${tr.top.syncNow} (⌘R)`}
              aria-label={tr.top.syncNow}
            >
              <IconSync size={12.5} className={isTransferring ? "spin" : undefined} />
            </button>
          </div>

          <button
            type="button"
            className="side-sync-meta-btn"
            onClick={() => onSelectNav("remotes")}
            tabIndex={collapsed ? -1 : 0}
          >
            <span className="side-sync-meta tabular">
              <span className="side-sync-provider truncate">{providerLabel}</span>
              {quotaReadout && (
                <span className="side-sync-quota">{quotaReadout}</span>
              )}
            </span>
            <span className="side-sync-bar-track" aria-hidden="true">
              <span
                className={`side-sync-bar-fill tone-${barTone} ${
                  isTransferring && indicator.progressPercent === null ? "indeterminate" : ""
                }`}
                style={
                  !(isTransferring && indicator.progressPercent === null)
                    ? { width: `${barPercent}%` }
                    : undefined
                }
              />
            </span>
          </button>
        </div>
      </div>
    </aside>
  );
}
