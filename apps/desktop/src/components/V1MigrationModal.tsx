import { useEffect, useState } from "react";
import {
  HumaBirdMark,
  IconAlert,
  IconCheck,
  IconFolder,
  IconLock,
  IconShieldCheck,
  IconSync,
  IconX,
} from "./Icons.tsx";
import { shortenHomePath } from "../lib/agent-icons-data.ts";
import type { TranslationBundle } from "../lib/i18n.ts";
import { formatIpcError, humaApi } from "../lib/ipc.ts";
import type { V1MigrationReport, V1MigrationStatus } from "../lib/types.ts";

interface V1MigrationModalProps {
  open: boolean;
  status: V1MigrationStatus | null;
  tr: TranslationBundle;
  onClose: () => void;
  onMigrated: (report: V1MigrationReport) => void;
  onNotify: (msg: string, tone?: "info" | "success" | "error") => void;
}

export function V1MigrationModal({
  open,
  status,
  tr,
  onClose,
  onMigrated,
  onNotify,
}: V1MigrationModalProps) {
  const [passphrase, setPassphrase] = useState("");
  const [running, setRunning] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [report, setReport] = useState<V1MigrationReport | null>(null);

  useEffect(() => {
    if (open) {
      setPassphrase("");
      setError(null);
      setReport(status?.report ?? null);
    }
  }, [open, status?.report]);

  useEffect(() => {
    if (!open) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !running) {
        onClose();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [open, running, onClose]);

  if (!open) return null;

  const m = tr.migration;
  const v1Path = shortenHomePath(status?.v1HomePath ?? "~/.huma/repo");
  const v2Path = shortenHomePath(status?.v2HomePath ?? "~/.huma/v2");

  const handleRunMigration = async () => {
    if (running) return;
    setRunning(true);
    setError(null);
    try {
      const res = await humaApi.runV1Migration({
        passphrase: passphrase.trim() || undefined,
      });
      setReport(res);
      onMigrated(res);
      onNotify(m.completeTitle, "success");
    } catch (err) {
      const clean = formatIpcError(err);
      setError(clean);
      onNotify(clean, "error");
    } finally {
      setRunning(false);
    }
  };

  return (
    <div
      className="modal-backdrop"
      role="presentation"
      onClick={(e) => {
        if (e.target === e.currentTarget && !running) {
          onClose();
        }
      }}
    >
      <div
        className="uninstall-modal"
        role="dialog"
        aria-modal="true"
        aria-labelledby="v1-migration-modal-title"
      >
        <div className="update-modal-header">
          <div className="update-modal-title-wrap" style={{ display: "flex", alignItems: "center", gap: 10 }}>
            <span className="huma-inline-mark huma-inline-mark-md" aria-hidden="true">
              <HumaBirdMark size={16} />
            </span>
            <h2 id="v1-migration-modal-title" className="update-modal-title">
              {m.modalTitle}
            </h2>
          </div>
          <button
            type="button"
            className="icon-btn plain chrome"
            aria-label={m.laterBtn}
            disabled={running}
            onClick={onClose}
          >
            <IconX size={11} />
          </button>
        </div>

        <div className="update-modal-body">
          <p className="uninstall-modal-desc">{m.modalSubtitle}</p>

          <div className="notice-box notice-green">
            <IconShieldCheck size={14} />
            <span>{m.safetyGuarantee}</span>
          </div>

          <div className="onboard-section-list">
            <div className="onboard-row">
              <span className="onboard-row-title" style={{ display: "inline-flex", alignItems: "center", gap: 7 }}>
                <IconFolder size={13} />
                <span>{m.sourcePathLabel}</span>
              </span>
              <span className="mono selectable" style={{ fontSize: 12, color: "var(--muted)" }}>
                {v1Path}
              </span>
            </div>
            <div className="onboard-row">
              <span className="onboard-row-title" style={{ display: "inline-flex", alignItems: "center", gap: 7 }}>
                <IconFolder size={13} />
                <span>{m.targetPathLabel}</span>
              </span>
              <span className="mono selectable" style={{ fontSize: 12, color: "var(--fg)" }}>
                {v2Path}
              </span>
            </div>
          </div>

          {!report ? (
            <label className="field">
              <span className="field-label">
                <IconLock size={11} />
                <span>{m.passphraseLabel}</span>
              </span>
              <input
                type="password"
                className="input"
                value={passphrase}
                disabled={running}
                onChange={(e) => setPassphrase(e.target.value)}
                placeholder={m.passphrasePlaceholder}
              />
            </label>
          ) : (
            <div style={{ display: "flex", flexDirection: "column", gap: 10 }}>
              <div className="notice-box notice-green">
                <IconCheck size={14} />
                <div style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: 8 }}>
                  <span style={{ fontWeight: 580 }}>{m.completeTitle}</span>
                  {report.v1Untouched && (
                    <span className="pill pill-green">{m.v1UntouchedBadge}</span>
                  )}
                </div>
              </div>

              <div className="migration-stats-grid tabular">
                <div className="migration-stat-cell">
                  <span className="migration-stat-label">{m.statProjects}</span>
                  <span className="migration-stat-val">{report.projectsMigrated}</span>
                </div>
                <div className="migration-stat-cell">
                  <span className="migration-stat-label">{m.statSessions}</span>
                  <span className="migration-stat-val">{report.sessionsMigrated}</span>
                </div>
                <div className="migration-stat-cell">
                  <span className="migration-stat-label">{m.statHeads}</span>
                  <span className="migration-stat-val">{report.headsMigrated}</span>
                </div>
                <div className="migration-stat-cell">
                  <span className="migration-stat-label">{m.statTurns}</span>
                  <span className="migration-stat-val">{report.turnsMigrated}</span>
                </div>
                <div className="migration-stat-cell">
                  <span className="migration-stat-label">{m.statArtifacts}</span>
                  <span className="migration-stat-val">{report.artifactsMigrated}</span>
                </div>
              </div>

              {report.missingBlobsCount > 0 && (
                <div className="notice-box notice-amber">
                  <IconAlert size={14} />
                  <span>{m.missingBlobsWarn(report.missingBlobsCount)}</span>
                </div>
              )}
            </div>
          )}

          {error && (
            <div className="notice-box notice-red" role="alert">
              <IconAlert size={14} />
              <span className="selectable">{error}</span>
            </div>
          )}
        </div>

        <div className="update-modal-footer">
          <span style={{ fontSize: 11.5, color: "var(--muted)" }}>
            {m.v1UntouchedBadge}
          </span>
          <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
            {!report ? (
              <>
                <button
                  type="button"
                  className="btn chrome"
                  disabled={running}
                  onClick={onClose}
                >
                  {m.laterBtn}
                </button>
                <button
                  type="button"
                  className="btn btn-primary chrome"
                  disabled={running}
                  onClick={() => void handleRunMigration()}
                >
                  {running ? (
                    <>
                      <IconSync size={12} className="spin" />
                      <span>{m.migratingBtn}</span>
                    </>
                  ) : (
                    <span>{m.startBtn}</span>
                  )}
                </button>
              </>
            ) : (
              <button type="button" className="btn btn-primary chrome" onClick={onClose}>
                {m.doneBtn}
              </button>
            )}
          </div>
        </div>
      </div>
    </div>
  );
}
