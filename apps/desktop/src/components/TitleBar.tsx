import type { TranslationBundle } from "../lib/i18n.ts";
import type { DesktopUpdateState, NavView } from "../lib/types.ts";
import { formatTitleBarUpdatePill } from "../lib/update-helpers.ts";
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
  const updatePillInfo = formatTitleBarUpdatePill(updateState, tr);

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
        {updatePillInfo && (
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
