import { useEffect, useMemo } from "react";
import { IconAlert, IconX } from "./Icons.tsx";
import { RichInlineText } from "./RichInlineText.tsx";
import { normalizeVersion, resolveUpdateChangelog } from "../lib/changelog-merge.ts";
import { formatBytes, formatSpeed, type TranslationBundle } from "../lib/i18n.ts";
import type { DesktopUpdateState, Locale } from "../lib/types.ts";

interface UpdateModalProps {
  open: boolean;
  updateState: DesktopUpdateState | null;
  daemonUploading: boolean;
  locale: Locale;
  tr: TranslationBundle;
  onClose: () => void;
  onSnooze3Days: () => void;
  onSkipVersion: (version: string) => void;
  onStartDownload: () => void;
  onCancelDownload: () => void;
  onRestartAndInstall: () => void;
  onLaterOnQuit: () => void;
  onOpenReleasePage: (url: string) => void;
}

export function UpdateModal({
  open,
  updateState,
  daemonUploading,
  locale,
  tr,
  onClose,
  onSnooze3Days,
  onSkipVersion,
  onStartDownload,
  onCancelDownload,
  onRestartAndInstall,
  onLaterOnQuit,
  onOpenReleasePage,
}: UpdateModalProps) {
  useEffect(() => {
    if (!open) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [open, onClose]);

  const changelog = useMemo(() => {
    if (!updateState) return null;
    return resolveUpdateChangelog(updateState, locale);
  }, [updateState, locale]);

  if (!open || !updateState || !changelog) return null;

  const phase = updateState.phase;
  const busy =
    phase === "downloading" ||
    phase === "reconnecting" ||
    phase === "verifying" ||
    phase === "unpacking";

  const currentVer = normalizeVersion(updateState.currentVersion);
  const latestVer = changelog.latestVersion || normalizeVersion(updateState.latestVersion ?? currentVer);
  const totalBytes = updateState.totalBytes ?? updateState.assetSizeBytes ?? 0;
  const downloadedBytes = updateState.bytesDownloaded ?? 0;
  const pct =
    phase === "verifying" || phase === "unpacking" || phase === "readyToRestart"
      ? 100
      : totalBytes > 0
        ? Math.min(100, Math.round((downloadedBytes / totalBytes) * 100))
        : 0;

  const phaseText =
    phase === "reconnecting"
      ? tr.updateModal.phaseReconnect
      : phase === "verifying"
        ? tr.updateModal.phaseVerify
        : phase === "unpacking"
          ? tr.updateModal.phaseUnpack
          : tr.updateModal.phaseDownload;

  const releaseUrl =
    updateState.releaseUrl ||
    `https://github.com/langchou/huma/releases/tag/v${latestVer}`;

  return (
    <div
      className="modal-backdrop"
      role="dialog"
      aria-modal="true"
      aria-labelledby="huma-update-modal-title"
      onClick={onClose}
    >
      <div className="update-modal" onClick={(e) => e.stopPropagation()}>
        {/* Magpie Single-Line Header: "更新到 vX.Y.Z   自 vCurrent 以来的更新内容" */}
        <div className="update-modal-header">
          <div className="update-modal-title-wrap">
            <h3 id="huma-update-modal-title" className="update-modal-title tabular">
              {tr.updateModal.heading(latestVer)}
            </h3>
            <span className="update-modal-since tabular">
              {tr.updateModal.since(currentVer)}
            </span>
          </div>
          <button
            type="button"
            className="icon-btn plain chrome"
            onClick={onClose}
            aria-label="Close"
          >
            <IconX size={12} />
          </button>
        </div>

        {/* Scrollable Multi-Version Changelog Body */}
        <div className="update-modal-body">
          <div
            className="tabular"
            style={{
              display: "flex",
              flexWrap: "wrap",
              alignItems: "center",
              justifyContent: "space-between",
              gap: 8,
              fontSize: 12,
              color: "var(--muted)",
            }}
          >
            <span>
              {tr.updateModal.versionSpan(
                Math.max(1, changelog.stackedCount),
                changelog.firstNewVersion || latestVer,
                latestVer,
              )}
            </span>
            <span className="mono">
              v{currentVer} → v{latestVer}
              {totalBytes > 0 ? ` · ${formatBytes(totalBytes)}` : ""}
            </span>
          </div>

          {/* Active Download / Verify / Unpack Progress */}
          {busy && (
            <div className="update-progress-box">
              <div
                style={{
                  display: "flex",
                  flexWrap: "wrap",
                  alignItems: "center",
                  justifyContent: "space-between",
                  gap: 8,
                  fontSize: 12,
                }}
              >
                <span>{phaseText}</span>
                <span className="mono tabular" style={{ color: "var(--muted)" }}>
                  {pct}%
                  {totalBytes > 0
                    ? ` · ${formatBytes(downloadedBytes)} / ${formatBytes(totalBytes)}`
                    : ""}
                  {phase === "downloading" && updateState.bytesPerSecond
                    ? ` · ${formatSpeed(updateState.bytesPerSecond)}`
                    : ""}
                </span>
              </div>
              <div className="progress-track">
                <div className="progress-fill" style={{ width: `${pct}%` }} />
              </div>
            </div>
          )}

          {/* Error Notice */}
          {phase === "error" && updateState.error && (
            <div
              className="notice-box"
              style={{
                background: "var(--red-soft)",
                border: "1px solid color-mix(in srgb, var(--red) 35%, transparent)",
                color: "var(--fg)",
              }}
            >
              <span className="status-err-mark">
                <IconX size={9} />
              </span>
              <span>{updateState.error}</span>
            </div>
          )}

          {/* Daemon Busy Warning */}
          {phase === "readyToRestart" && daemonUploading && (
            <div className="notice-box notice-amber">
              <IconAlert size={14} />
              <span>{tr.updateModal.daemonBusyWarn}</span>
            </div>
          )}

          {!updateState.canSelfUpdate && (
            <div className="notice-box notice-amber">
              <IconAlert size={14} />
              <span>{updateState.stuckReason || tr.updateModal.manualOnlyNote}</span>
            </div>
          )}

          {/* Grouped Categories with Counts + Per-Bullet Originating Version Tag */}
          {changelog.sections.length === 0 ? (
            <div style={{ fontSize: 12.5, color: "var(--muted)" }}>
              {tr.updateModal.noNotes}
            </div>
          ) : (
            <div style={{ display: "flex", flexDirection: "column", gap: 15 }}>
              {changelog.sections.map((sec) => (
                <div key={sec.title} className="changelog-group">
                  <div className="changelog-group-head">
                    <span className="changelog-group-title">{sec.title}</span>
                    <span className="changelog-group-count">{sec.items.length}</span>
                  </div>
                  <ul className="changelog-list">
                    {sec.items.map((item, idx) => (
                      <li key={idx} className="selectable">
                        <RichInlineText text={item.text} />
                        {item.version && (
                          <span className="changelog-ver-tag">{item.version}</span>
                        )}
                      </li>
                    ))}
                  </ul>
                </div>
              ))}
            </div>
          )}
        </div>

        {/* Footer */}
        <div className="update-modal-footer">
          <div style={{ display: "flex", alignItems: "center", gap: 12 }}>
            {!busy ? (
              <>
                <button
                  type="button"
                  className="btn-link chrome"
                  style={{ color: "var(--muted)" }}
                  onClick={onSnooze3Days}
                >
                  {tr.updateModal.remind3d}
                </button>
                <button
                  type="button"
                  className="btn-link chrome"
                  style={{ color: "var(--muted)" }}
                  onClick={() => onSkipVersion(latestVer)}
                >
                  {tr.updateModal.skipVer}
                </button>
                <button
                  type="button"
                  className="btn-link chrome"
                  onClick={() => onOpenReleasePage(releaseUrl)}
                >
                  {tr.updateModal.releasePage}
                </button>
              </>
            ) : (
              <button
                type="button"
                className="btn-link chrome"
                onClick={() => onOpenReleasePage(releaseUrl)}
              >
                {tr.updateModal.releasePage}
              </button>
            )}
          </div>

          <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
            {busy ? (
              <button type="button" className="btn chrome" onClick={onCancelDownload}>
                {tr.updateModal.cancel}
              </button>
            ) : !updateState.canSelfUpdate ? (
              <>
                <button type="button" className="btn btn-ghost chrome" onClick={onClose}>
                  {tr.updateModal.later}
                </button>
                <button
                  type="button"
                  className="btn btn-primary chrome"
                  onClick={() => onOpenReleasePage(releaseUrl)}
                >
                  {tr.updateModal.releasePage}
                </button>
              </>
            ) : phase === "readyToRestart" ? (
              <>
                <button type="button" className="btn btn-ghost chrome" onClick={onLaterOnQuit}>
                  {tr.updateModal.later}
                </button>
                <button
                  type="button"
                  className="btn btn-primary chrome"
                  onClick={onRestartAndInstall}
                >
                  {tr.updateModal.restartNow}
                </button>
              </>
            ) : (
              <>
                <button type="button" className="btn btn-ghost chrome" onClick={onClose}>
                  {tr.updateModal.later}
                </button>
                <button
                  type="button"
                  className="btn btn-primary chrome"
                  onClick={onStartDownload}
                >
                  {phase === "error" ? tr.updateModal.retry : tr.updateModal.downloadInstall}
                </button>
              </>
            )}
          </div>
        </div>
      </div>
    </div>
  );
}
