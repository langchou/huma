import type { TranslationBundle } from "../lib/i18n.ts";
import type { DesktopUpdateState } from "../lib/types.ts";
import { formatTitleBarUpdatePill } from "../lib/update-helpers.ts";
import { HumaBirdMark, IconArrowUp, IconSidebar, IconX } from "./Icons.tsx";

interface TitleBarProps {
  platform: "macos" | "windows" | "linux";
  sidebarCollapsed: boolean;
  updateState: DesktopUpdateState | null;
  tr: TranslationBundle;
  onToggleSidebar: () => void;
  onOpenUpdateModal: () => void;
  onSnoozeUpdate: () => void;
}

export function TitleBar({
  platform,
  sidebarCollapsed,
  updateState,
  tr,
  onToggleSidebar,
  onOpenUpdateModal,
  onSnoozeUpdate,
}: TitleBarProps) {
  const updatePillInfo = formatTitleBarUpdatePill(updateState, tr);
  const hasVisibleChrome = sidebarCollapsed || Boolean(updatePillInfo);

  if (!hasVisibleChrome) {
    return (
      <header
        className={`topbar topbar-drag-strip chrome ${
          platform === "macos" ? "platform-macos" : ""
        }`}
        data-tauri-drag-region
        aria-hidden="true"
      />
    );
  }

  return (
    <header
      className={`topbar has-chrome chrome ${platform === "macos" ? "platform-macos" : ""} ${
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
              data-kubai-trigger
              onClick={onToggleSidebar}
              title={`${tr.top.expandSidebar} (⌘\\)`}
              aria-label={tr.top.expandSidebar}
            >
              <IconSidebar size={15} />
            </button>
            <span className="topbar-collapsed-brand" aria-hidden="true">
              <span className="huma-inline-mark huma-inline-mark-sm">
                <HumaBirdMark size={15} />
              </span>
              <span className="topbar-brand-wordmark">{tr.appName}</span>
            </span>
          </div>
        )}
      </div>

      <div className="topbar-right">
        {updatePillInfo && (
          <div className="update-pill-wrap">
            <button
              type="button"
              data-kubai-trigger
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
                data-kubai-trigger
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
      </div>
    </header>
  );
}
