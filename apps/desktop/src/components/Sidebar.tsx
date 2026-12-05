import type { TranslationBundle } from "../lib/i18n.ts";
import { stripAnsi } from "../lib/ipc.ts";
import { computePullProgressPercent, formatQuotaBytes } from "../lib/quota-helpers.ts";
import type { DaemonStatusReport, NavView } from "../lib/types.ts";
import {
  HumaBirdMark,
  IconAgents,
  IconAlert,
  IconArrowUp,
  IconCheck,
  IconHistory,
  IconOverview,
  IconPause,
  IconPower,
  IconRemotes,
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
  commitsCount: number;
  remotesCount: number;
  daemon: DaemonStatusReport | null;
  defaultRemote: string | null;
  appVersion: string;
  tr: TranslationBundle;
  onSelectNav: (nav: NavView) => void;
  onToggleSidebar: () => void;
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

function renderDaemonIcon(indicator: DaemonIndicator) {
  switch (indicator.icon) {
    case "sync":
      return <IconSync size={13} className={indicator.spinning ? "spin" : undefined} />;
    case "check":
      return <IconCheck size={13} />;
    case "cloud":
      return <IconRemotes size={13} />;
    case "pause":
      return <IconPause size={13} />;
    case "pending":
      return <IconArrowUp size={13} />;
    case "alert":
      return <IconAlert size={13} />;
    case "stopped":
      return <IconPower size={13} />;
  }
}

export function Sidebar({
  platform,
  nav,
  collapsed,
  connectedAgentsCount,
  sessionsCount,
  commitsCount,
  remotesCount,
  daemon,
  defaultRemote,
  appVersion,
  tr,
  onSelectNav,
  onToggleSidebar,
}: SidebarProps) {
  const navItems: Array<{
    id: NavView;
    label: string;
    icon: React.ReactNode;
    badge?: number;
  }> = [
    { id: "overview", label: tr.nav.overview, icon: <IconOverview size={15} /> },
    {
      id: "agents",
      label: tr.nav.agents,
      icon: <IconAgents size={15} />,
      badge: connectedAgentsCount,
    },
    {
      id: "sessions",
      label: tr.nav.sessions,
      icon: <IconSessions size={15} />,
      badge: sessionsCount,
    },
    {
      id: "history",
      label: tr.nav.history,
      icon: <IconHistory size={15} />,
      badge: commitsCount,
    },
    {
      id: "remotes",
      label: tr.nav.remotes,
      icon: <IconRemotes size={15} />,
      badge: remotesCount,
    },
    { id: "settings", label: tr.nav.settings, icon: <IconSettings size={15} /> },
  ];

  const indicator = getDaemonIndicator(daemon, tr);

  return (
    <aside
      className={`sidebar chrome ${collapsed ? "collapsed" : ""}`}
      aria-hidden={collapsed}
    >
      <div
        className={`sidebar-head ${platform === "macos" ? "platform-macos" : ""}`}
        data-tauri-drag-region
      >
        {platform !== "macos" && (
          <span className="huma-inline-mark huma-inline-mark-md" aria-hidden="true">
            <HumaBirdMark size={16} />
          </span>
        )}
        <div className="sidebar-head-actions">
          <button
            type="button"
            className="icon-btn plain"
            onClick={onToggleSidebar}
            tabIndex={collapsed ? -1 : 0}
            title={tr.top.collapseSidebar}
            aria-label={tr.top.collapseSidebar}
          >
            <IconSidebar size={15} />
          </button>
          {platform === "macos" && (
            <span className="huma-inline-mark huma-inline-mark-md" aria-hidden="true">
              <HumaBirdMark size={16} />
            </span>
          )}
        </div>
      </div>

      <div className="sidebar-body">
        <nav className="sidebar-nav" aria-label="Main navigation">
          {navItems.map((item) => (
            <button
              key={item.id}
              type="button"
              className={`nav-item ${nav === item.id ? "active" : ""}`}
              onClick={() => onSelectNav(item.id)}
              tabIndex={collapsed ? -1 : 0}
            >
              <span className="nav-item-left">
                {item.icon}
                <span className="truncate">{item.label}</span>
              </span>
              {item.badge !== undefined && <span className="nav-badge">{item.badge}</span>}
            </button>
          ))}
        </nav>

        <div className="sidebar-foot">
          <button
            type="button"
            className={`side-daemon-pill ${indicator.tone === "error" ? "tone-error" : ""}`}
            onClick={() => onSelectNav("overview")}
            title={indicator.tooltip}
            tabIndex={collapsed ? -1 : 0}
          >
            <div className="side-daemon-row">
              <span className={`side-daemon-icon tone-${indicator.tone}`} aria-hidden="true">
                {renderDaemonIcon(indicator)}
              </span>
              <span className="truncate tabular">{indicator.text}</span>
            </div>
            <div className="side-daemon-meta mono truncate tabular">
              {defaultRemote ?? tr.daemon.noRemote} · v{appVersion}
            </div>
            {indicator.progressPercent !== null && (
              <div className="side-daemon-progress" aria-hidden="true">
                <div
                  className="side-daemon-progress-fill"
                  style={{ width: `${indicator.progressPercent}%` }}
                />
              </div>
            )}
          </button>
        </div>
      </div>
    </aside>
  );
}
