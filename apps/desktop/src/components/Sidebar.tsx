import type { TranslationBundle } from "../lib/i18n.ts";
import type { DaemonStatusReport, NavView } from "../lib/types.ts";
import {
  IconAgents,
  IconHistory,
  IconOverview,
  IconRemotes,
  IconSessions,
  IconSettings,
  IconX,
} from "./Icons.tsx";

interface SidebarProps {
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
}

export function getDaemonIndicator(
  daemon: DaemonStatusReport | null,
  tr: TranslationBundle,
): {
  tone: "green" | "amber" | "accent" | "muted" | "error";
  text: string;
  pulse: boolean;
} {
  if (!daemon || !daemon.running) {
    return { tone: "muted", text: tr.daemon.stopped, pulse: false };
  }
  const st = daemon.state;
  if (st?.phase === "error" || st?.lastError) {
    return { tone: "error", text: tr.daemon.error, pulse: false };
  }
  if (st?.paused || st?.phase === "paused") {
    return { tone: "amber", text: tr.daemon.paused, pulse: false };
  }
  if (st?.phase === "uploading") {
    return { tone: "accent", text: tr.daemon.uploading, pulse: true };
  }
  if (st?.phase === "snapshotting") {
    return { tone: "accent", text: tr.daemon.snapshotting, pulse: true };
  }
  if (st && (st.pendingUpload || st.pendingUploadCommits > 0)) {
    return {
      tone: "amber",
      text: `${tr.daemon.waiting} (${st.pendingUploadCommits})`,
      pulse: true,
    };
  }
  if (st?.phase === "watching") {
    return { tone: "green", text: tr.daemon.watching, pulse: true };
  }
  return { tone: "green", text: tr.daemon.synced, pulse: false };
}

export function Sidebar({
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
    <aside className={`sidebar chrome ${collapsed ? "collapsed" : ""}`}>
      <nav className="sidebar-nav" aria-label="Main navigation">
        {navItems.map((item) => (
          <button
            key={item.id}
            type="button"
            className={`nav-item ${nav === item.id ? "active" : ""}`}
            onClick={() => onSelectNav(item.id)}
            title={collapsed ? item.label : undefined}
          >
            <span className="nav-item-left">
              {item.icon}
              {!collapsed && <span className="truncate">{item.label}</span>}
            </span>
            {!collapsed && item.badge !== undefined && (
              <span className="nav-badge">{item.badge}</span>
            )}
          </button>
        ))}
      </nav>

      <div className="sidebar-foot">
        <button
          type="button"
          className="side-daemon-pill"
          onClick={() => onSelectNav("overview")}
          title={indicator.text}
        >
          <div className="side-daemon-row">
            {indicator.tone === "error" ? (
              <span className="status-err-mark" aria-label="Error">
                <IconX size={9} />
              </span>
            ) : (
              <span
                className={`status-dot ${indicator.tone} ${indicator.pulse ? "pulse" : ""}`}
              />
            )}
            {!collapsed && <span className="truncate">{indicator.text}</span>}
          </div>
          {!collapsed && (
            <div className="side-daemon-meta mono truncate tabular">
              {defaultRemote ?? tr.daemon.noRemote} · v{appVersion}
            </div>
          )}
        </button>
      </div>
    </aside>
  );
}
