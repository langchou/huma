import type { TranslationBundle } from "../lib/i18n.ts";
import { formatSpeed } from "../lib/i18n.ts";
import type {
  DesktopUpdateState,
  Locale,
  NavView,
  ThemePreference,
} from "../lib/types.ts";
import {
  HumaBirdMark,
  IconArrowUp,
  IconMonitor,
  IconMoon,
  IconSidebar,
  IconSun,
  IconSync,
  IconX,
} from "./Icons.tsx";

interface TitleBarProps {
  platform: "macos" | "windows" | "linux";
  nav: NavView;
  locale: Locale;
  theme: ThemePreference;
  sidebarCollapsed: boolean;
  syncing: boolean;
  updateState: DesktopUpdateState | null;
  tr: TranslationBundle;
  onToggleSidebar: () => void;
  onOpenUpdateModal: () => void;
  onSnoozeUpdate: () => void;
  onSyncNow: () => void;
  onCycleTheme: () => void;
  onToggleLanguage: () => void;
}

function isSnoozed(snoozedUntil?: string | null): boolean {
  if (!snoozedUntil) return false;
  const ts = Date.parse(snoozedUntil);
  return !Number.isNaN(ts) && ts > Date.now();
}

export function TitleBar({
  platform,
  nav,
  locale,
  theme,
  sidebarCollapsed,
  syncing,
  updateState,
  tr,
  onToggleSidebar,
  onOpenUpdateModal,
  onSnoozeUpdate,
  onSyncNow,
  onCycleTheme,
  onToggleLanguage,
}: TitleBarProps) {
  const showUpdatePill = (() => {
    if (!updateState) return false;
    const { phase, snoozedUntil, skippedVersion, latestVersion } = updateState;
    if (phase === "idle" || phase === "upToDate" || phase === "checking") return false;
    if (phase === "available" || phase === "readyToRestart") {
      if (isSnoozed(snoozedUntil)) return false;
      if (skippedVersion && latestVersion && skippedVersion.replace(/^v/i, "") === latestVersion.replace(/^v/i, "")) {
        return false;
      }
    }
    return true;
  })();

  const updatePillInfo = (() => {
    if (!updateState) return null;
    const { phase, bytesDownloaded, totalBytes, bytesPerSecond } = updateState;
    if (phase === "downloading" || phase === "reconnecting") {
      const pct =
        totalBytes && totalBytes > 0 && bytesDownloaded !== undefined
          ? Math.min(100, Math.round((bytesDownloaded / totalBytes) * 100))
          : 0;
      const spd = bytesPerSecond ? ` · ${formatSpeed(bytesPerSecond)}` : "";
      return {
        label: `${tr.top.updateDownloading} ${pct}%${spd}`,
        canSnooze: false,
        isError: false,
      };
    }
    if (phase === "verifying" || phase === "unpacking") {
      return { label: tr.top.updateVerifying, canSnooze: false, isError: false };
    }
    if (phase === "readyToRestart") {
      return { label: tr.top.updateReady, canSnooze: true, isError: false };
    }
    if (phase === "error") {
      return { label: tr.top.updateFailed, canSnooze: true, isError: true };
    }
    return { label: tr.top.updateAvailable, canSnooze: true, isError: false };
  })();

  const themeTitle =
    theme === "system"
      ? tr.top.themeSystem
      : theme === "light"
        ? tr.top.themeLight
        : tr.top.themeDark;

  return (
    <header
      className={`topbar chrome ${platform === "macos" ? "platform-macos" : ""}`}
      data-tauri-drag-region
    >
      <div className="topbar-left" data-tauri-drag-region>
        <button
          type="button"
          className="icon-btn plain"
          onClick={onToggleSidebar}
          title={sidebarCollapsed ? tr.top.expandSidebar : tr.top.collapseSidebar}
          aria-label={sidebarCollapsed ? tr.top.expandSidebar : tr.top.collapseSidebar}
        >
          <IconSidebar size={14} />
        </button>

        <div className="topbar-brand" data-tauri-drag-region>
          <span className="huma-brand-tile huma-brand-tile-sm" aria-hidden="true">
            <HumaBirdMark size={14} />
          </span>
          <span>{tr.appName}</span>
          <span className="topbar-crumb-sep">/</span>
          <span className="topbar-crumb">{tr.nav[nav]}</span>
        </div>
      </div>

      <div className="topbar-right">
        {showUpdatePill && updatePillInfo && (
          <div className="update-pill-wrap">
            <button
              type="button"
              onClick={onOpenUpdateModal}
              className={`update-pill tabular ${updatePillInfo.isError ? "error" : ""}`}
            >
              {updatePillInfo.isError ? <IconX size={11} /> : <IconArrowUp size={12} />}
              <span>{updatePillInfo.label}</span>
            </button>
            {updatePillInfo.canSnooze && (
              <button
                type="button"
                className="update-snooze-x"
                title={tr.top.snoozeTip}
                aria-label={tr.top.snoozeTip}
                onClick={(e) => {
                  e.stopPropagation();
                  onSnoozeUpdate();
                }}
              >
                <IconX size={9} />
              </button>
            )}
          </div>
        )}

        <button
          type="button"
          className="btn btn-sm"
          onClick={onSyncNow}
          disabled={syncing}
        >
          <IconSync size={13} className={syncing ? "spin" : undefined} />
          <span>{syncing ? tr.top.syncing : tr.top.syncNow}</span>
        </button>

        <button
          type="button"
          className="icon-btn"
          onClick={onCycleTheme}
          title={themeTitle}
          aria-label={themeTitle}
        >
          {theme === "system" ? (
            <IconMonitor size={14} />
          ) : theme === "light" ? (
            <IconSun size={14} />
          ) : (
            <IconMoon size={14} />
          )}
        </button>

        <button
          type="button"
          className="btn btn-sm mono"
          onClick={onToggleLanguage}
          title={tr.settings.language}
          style={{ minWidth: 32, padding: "0 7px" }}
        >
          {locale === "zh-CN" ? "EN" : "中"}
        </button>
      </div>
    </header>
  );
}
