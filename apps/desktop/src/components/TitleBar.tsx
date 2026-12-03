import type { TranslationBundle } from "../lib/i18n.ts";
import { formatSpeed } from "../lib/i18n.ts";
import type { DesktopUpdateState, NavView } from "../lib/types.ts";
import { HumaBirdMark, IconArrowUp, IconSidebar, IconSync, IconX } from "./Icons.tsx";

interface TitleBarProps {
  platform: "macos" | "windows" | "linux";
  nav: NavView;
  sidebarCollapsed: boolean;
  syncing: boolean;
  updateState: DesktopUpdateState | null;
  tr: TranslationBundle;
  onToggleSidebar: () => void;
  onOpenUpdateModal: () => void;
  onSnoozeUpdate: () => void;
  onSyncNow: () => void;
}

function isSnoozed(snoozedUntil?: string | null): boolean {
  if (!snoozedUntil) return false;
  const ts = Date.parse(snoozedUntil);
  return !Number.isNaN(ts) && ts > Date.now();
}

export function TitleBar({
  platform,
  nav,
  sidebarCollapsed,
  syncing,
  updateState,
  tr,
  onToggleSidebar,
  onOpenUpdateModal,
  onSnoozeUpdate,
  onSyncNow,
}: TitleBarProps) {
  const showUpdatePill = (() => {
    if (!updateState) return false;
    const { phase, snoozedUntil, skippedVersion, latestVersion } = updateState;
    if (phase === "idle" || phase === "upToDate" || phase === "checking") return false;
    if (phase === "available" || phase === "readyToRestart") {
      if (isSnoozed(snoozedUntil)) return false;
      if (
        skippedVersion &&
        latestVersion &&
        skippedVersion.replace(/^v/i, "") === latestVersion.replace(/^v/i, "")
      ) {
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

  const syncLabel = syncing ? tr.top.syncing : tr.top.syncNow;

  return (
    <header
      className={`topbar chrome ${platform === "macos" ? "platform-macos" : ""} ${
        sidebarCollapsed ? "sidebar-collapsed" : ""
      }`}
      data-tauri-drag-region
    >
      <div className="topbar-left" data-tauri-drag-region>
        {sidebarCollapsed && (
          <div className="topbar-collapsed-controls">
            <button
              type="button"
              className="icon-btn plain"
              onClick={onToggleSidebar}
              title={tr.top.expandSidebar}
              aria-label={tr.top.expandSidebar}
            >
              <IconSidebar size={15} />
            </button>
            <span className="huma-inline-mark huma-inline-mark-md" aria-hidden="true">
              <HumaBirdMark size={16} />
            </span>
            <span className="topbar-crumb-divider" aria-hidden="true" />
          </div>
        )}

        <span className="topbar-crumb truncate" data-tauri-drag-region>
          {tr.nav[nav]}
        </span>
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
          className="icon-btn plain topbar-sync-btn"
          onClick={onSyncNow}
          disabled={syncing}
          title={syncLabel}
          aria-label={syncLabel}
        >
          <IconSync size={15} className={syncing ? "spin" : undefined} />
        </button>
      </div>
    </header>
  );
}
