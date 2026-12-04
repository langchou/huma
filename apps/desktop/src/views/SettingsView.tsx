import { useEffect, useRef, useState } from "react";
import { AgentIcon } from "../components/AgentIcon.tsx";
import {
  HumaBirdMark,
  IconAlert,
  IconCheck,
  IconChevronDown,
  IconChevronRight,
  IconExternalLink,
  IconFolder,
  IconLock,
  IconShieldCheck,
  IconSliders,
  IconSync,
  IconX,
} from "../components/Icons.tsx";
import {
  resolveAuditEntryHarness,
  shortenHomePath,
  splitCatalogAgents,
  splitDetectedByConnection,
} from "../lib/agent-icons-data.ts";
import {
  formatBytes,
  formatSpeed,
  getHarnessMeta,
  type TranslationBundle,
} from "../lib/i18n.ts";
import { formatIpcError, humaApi } from "../lib/ipc.ts";
import { summarizeDirectoryAudit } from "../lib/permissions-helper.ts";
import { formatQuotaBytes } from "../lib/quota-helpers.ts";
import type {
  AppBootstrap,
  AutostartStatus,
  ConfigPatch,
  DaemonLogsResult,
  DesktopUpdateState,
  DetectedHarnessInfo,
  ExportGitLayoutResult,
  HarnessType,
  HumaConfig,
  LanguagePreference,
  LocalCoalesceResult,
  PermissionPane,
  PermissionsStatusReport,
  ResourceProfile,
  SettingsTab,
  ThemePreference,
  UninstallExecuteResponse,
  UninstallPreviewResponse,
  V1MigrationStatus,
} from "../lib/types.ts";

interface SettingsViewProps {
  tab: SettingsTab;
  bootstrap: AppBootstrap | null;
  config: HumaConfig | null;
  autostart: AutostartStatus | null;
  harnesses: DetectedHarnessInfo[];
  sessionCountsByHarness?: Record<string, number>;
  permissions: PermissionsStatusReport | null;
  checkingPermissions: boolean;
  updateState: DesktopUpdateState | null;
  migrationStatus: V1MigrationStatus | null;
  languagePref: LanguagePreference;
  theme: ThemePreference;
  tr: TranslationBundle;
  onSelectTab: (tab: SettingsTab) => void;
  onUpdateConfig: (patch: ConfigPatch) => Promise<void>;
  onChangeLanguage: (pref: LanguagePreference) => Promise<void>;
  onChangeTheme: (theme: ThemePreference) => void;
  onToggleAutostart: (enabled: boolean) => Promise<void>;
  onOpenMigrationWizard: () => void;
  onToggleHarness: (harness: HarnessType, enabled: boolean) => Promise<void>;
  onRescanHarnesses: () => Promise<void>;
  onSetupAntigravitySkill: (uninstall: boolean) => Promise<void>;
  onRefreshPermissions: () => Promise<void>;
  onOpenPermissionSettings: (pane: PermissionPane) => Promise<void>;
  onReopenOnboarding: () => Promise<void>;
  onCheckUpdates: () => Promise<void>;
  onOpenUpdateModal: () => void;
  onCopyText: (text: string) => void;
  onNotify: (msg: string, tone?: "info" | "success" | "error") => void;
}

export function SettingsView({
  tab,
  bootstrap,
  config,
  autostart,
  harnesses,
  sessionCountsByHarness = {},
  permissions,
  checkingPermissions,
  updateState,
  migrationStatus,
  languagePref,
  theme,
  tr,
  onSelectTab,
  onUpdateConfig,
  onChangeLanguage,
  onChangeTheme,
  onToggleAutostart,
  onOpenMigrationWizard,
  onToggleHarness,
  onRescanHarnesses,
  onSetupAntigravitySkill,
  onRefreshPermissions,
  onOpenPermissionSettings,
  onReopenOnboarding,
  onCheckUpdates,
  onOpenUpdateModal,
  onCopyText,
  onNotify,
}: SettingsViewProps) {
  const [deviceName, setDeviceName] = useState(config?.deviceName ?? "");
  const [mirror, setMirror] = useState(config?.update?.mirror ?? "");
  const [proxy, setProxy] = useState(config?.update?.proxy ?? "");
  const [idleDelay, setIdleDelay] = useState(config?.idleSeconds ?? 45);
  const [pollInterval, setPollInterval] = useState(config?.intervalSeconds ?? 10);

  const [daemonLogs, setDaemonLogs] = useState<DaemonLogsResult | null>(null);
  const [loadingLogs, setLoadingLogs] = useState(false);
  const [showOtherAgents, setShowOtherAgents] = useState(false);
  const [showNotFoundDirs, setShowNotFoundDirs] = useState(false);
  const [exportingGit, setExportingGit] = useState(false);
  const [gitExportResult, setGitExportResult] = useState<ExportGitLayoutResult | null>(null);
  const [localCoalesceBusy, setLocalCoalesceBusy] = useState<"preview" | "apply" | null>(null);
  const [localCoalesceResult, setLocalCoalesceResult] = useState<LocalCoalesceResult | null>(null);

  // Uninstall confirmation modal state
  const [uninstallOpen, setUninstallOpen] = useState(false);
  const [uninstallPurgeData, setUninstallPurgeData] = useState(false);
  const [uninstallPreview, setUninstallPreview] = useState<UninstallPreviewResponse | null>(null);
  const [loadingUninstallPreview, setLoadingUninstallPreview] = useState(false);
  const [uninstallPreviewError, setUninstallPreviewError] = useState<string | null>(null);
  const [uninstalling, setUninstalling] = useState(false);
  const [uninstallExecError, setUninstallExecError] = useState<string | null>(null);
  const [uninstallExecResult, setUninstallExecResult] = useState<UninstallExecuteResponse | null>(
    null,
  );
  const uninstallPreviewSeqRef = useRef(0);

  useEffect(() => {
    setDeviceName(config?.deviceName ?? "");
    setMirror(config?.update?.mirror ?? "");
    setProxy(config?.update?.proxy ?? "");
    setIdleDelay(config?.idleSeconds ?? 45);
    setPollInterval(config?.intervalSeconds ?? 10);
  }, [config]);

  const loadLogs = async () => {
    setLoadingLogs(true);
    try {
      const res = await humaApi.getDaemonLogs(120);
      setDaemonLogs(res);
    } catch (err) {
      onNotify(formatIpcError(err), "error");
    } finally {
      setLoadingLogs(false);
    }
  };

  useEffect(() => {
    if (tab === "daemon") {
      void loadLogs();
    }
  }, [tab]);

  useEffect(() => {
    if (!uninstallOpen) return;
    const seq = ++uninstallPreviewSeqRef.current;
    setLoadingUninstallPreview(true);
    setUninstallPreviewError(null);
    void humaApi
      .previewUninstall({
        removeCli: true,
        purgeData: uninstallPurgeData,
      })
      .then((res) => {
        if (uninstallPreviewSeqRef.current === seq) {
          setUninstallPreview(res);
        }
      })
      .catch((err) => {
        if (uninstallPreviewSeqRef.current === seq) {
          setUninstallPreviewError(formatIpcError(err));
        }
      })
      .finally(() => {
        if (uninstallPreviewSeqRef.current === seq) {
          setLoadingUninstallPreview(false);
        }
      });
  }, [uninstallOpen, uninstallPurgeData]);

  useEffect(() => {
    if (!uninstallOpen) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !uninstalling && !uninstallExecResult?.started) {
        setUninstallOpen(false);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [uninstallOpen, uninstalling, uninstallExecResult]);

  const openUninstallModal = () => {
    setUninstallPurgeData(false);
    setUninstallPreviewError(null);
    setUninstallExecError(null);
    setUninstallExecResult(null);
    setUninstallOpen(true);
  };

  const handleConfirmUninstall = async () => {
    if (uninstalling || uninstallExecResult?.started) return;
    setUninstalling(true);
    setUninstallExecError(null);
    try {
      const res = await humaApi.executeUninstall({
        removeCli: true,
        purgeData: uninstallPurgeData,
      });
      setUninstallExecResult(res);
      onNotify(tr.settings.uninstallStartedNotice, "info");
    } catch (err) {
      const msg = formatIpcError(err);
      setUninstallExecError(msg);
      onNotify(msg, "error");
      setUninstalling(false);
    }
  };

  const handleExportGitLayout = async () => {
    if (exportingGit) return;
    setExportingGit(true);
    try {
      const picked = await humaApi.pickDirectory({ title: tr.migration.gitExportTitle });
      if (!picked.path) return;
      const res = await humaApi.exportGitLayout({ outDir: picked.path });
      setGitExportResult(res);
      onNotify(
        tr.migration.gitExportSuccess(res.sessionsExported, res.turnsExported, res.outDir),
        "success",
      );
    } catch (err) {
      onNotify(formatIpcError(err), "error");
    } finally {
      setExportingGit(false);
    }
  };

  const handleCompactLocalStorage = async (dryRun: boolean) => {
    if (localCoalesceBusy) return;
    setLocalCoalesceBusy(dryRun ? "preview" : "apply");
    try {
      const res = await humaApi.compactLocalStorage({
        dryRun,
        keepRecentHours: 24,
        pruneOrphanCas: true,
      });
      setLocalCoalesceResult(res);
      if (!dryRun) {
        onNotify(
          tr.migration.localOptimizeToast(
            res.snapshotsRemoved,
            formatQuotaBytes(res.bytesReclaimed),
          ),
          "success",
        );
      }
    } catch (err) {
      onNotify(formatIpcError(err), "error");
    } finally {
      setLocalCoalesceBusy(null);
    }
  };

  const saveGeneralIdentity = () => {
    const patch: ConfigPatch = {};
    if (deviceName.trim() && deviceName.trim() !== config?.deviceName) {
      patch.deviceName = deviceName.trim();
    }
    if (Object.keys(patch).length > 0) {
      void onUpdateConfig(patch);
    }
  };

  const saveUpdateNetwork = () => {
    const nextMirror = mirror.trim() || null;
    const nextProxy = proxy.trim() || null;
    if (
      nextMirror !== (config?.update?.mirror ?? null) ||
      nextProxy !== (config?.update?.proxy ?? null)
    ) {
      void onUpdateConfig({
        update: {
          ...(config?.update ?? {}),
          mirror: nextMirror,
          proxy: nextProxy,
        },
      });
    }
  };

  const tabs: Array<[SettingsTab, string]> = [
    ["general", tr.settings.tabs.general],
    ["daemon", tr.settings.tabs.daemon],
    ["agents", tr.settings.tabs.agents],
    ["permissions", tr.settings.tabs.permissions],
    ["updates", tr.settings.tabs.updates],
  ];

  const platform = permissions?.platform ?? bootstrap?.platform ?? "macos";
  const isMac = platform === "macos";
  const fdaGranted = permissions?.fullDiskAccess === "granted";
  const dirAudit = summarizeDirectoryAudit(permissions?.directories ?? []);
  const { detected: detectedAgents, otherSupported: otherSupportedAgents } = splitCatalogAgents(
    harnesses,
    sessionCountsByHarness,
  );
  const { connected: connectedAgents, disconnected: disconnectedAgents } =
    splitDetectedByConnection(harnesses, sessionCountsByHarness);
  const activeAuditDirs = (permissions?.directories ?? []).filter(
    (entry) => entry.status !== "not_found",
  );
  const notFoundAuditDirs = (permissions?.directories ?? []).filter(
    (entry) => entry.status === "not_found",
  );
  const displayHumaHome = shortenHomePath(bootstrap?.humaHome ?? "~/.huma", bootstrap?.humaHome);

  const currentVersion = updateState?.currentVersion ?? bootstrap?.appVersion ?? "0.3.0";
  const updatePhase = updateState?.phase ?? "idle";
  const checkIntervalHours = config?.update?.checkIntervalHours ?? 6;
  const resourceProfile: ResourceProfile = config?.resourceProfile ?? "balanced";
  const localCoalesceHasReclaimable = Boolean(
    localCoalesceResult &&
      (localCoalesceResult.snapshotsRemoved > 0 ||
        localCoalesceResult.outboxEventsPruned > 0 ||
        localCoalesceResult.orphanPacksRemoved > 0 ||
        localCoalesceResult.orphanChunksRemoved > 0 ||
        localCoalesceResult.bytesReclaimed > 0),
  );
  const canConfirmLocalCoalesce = Boolean(
    localCoalesceResult?.dryRun && localCoalesceHasReclaimable,
  );

  return (
    <div className="page-scroll">
      <div className="page-wrap narrow">
        <div className="page-header">
          <h1 className="page-title">{tr.settings.title}</h1>
          <div className="segmented chrome">
            {tabs.map(([id, label]) => (
              <button
                key={id}
                type="button"
                className={`seg-btn ${tab === id ? "active" : ""}`}
                onClick={() => onSelectTab(id)}
              >
                {label}
              </button>
            ))}
          </div>
        </div>

        {/* Tab 1: General */}
        {tab === "general" && (
          <div style={{ display: "flex", flexDirection: "column", gap: 16 }}>
            <div className="list">
            <div className="list-row" style={{ flexWrap: "wrap" }}>
              <div>
                <div style={{ fontWeight: 540 }}>{tr.settings.theme}</div>
                <div style={{ fontSize: 11.5, color: "var(--muted)" }}>
                  {tr.settings.themeDesc}
                </div>
              </div>
              <div className="segmented chrome">
                <button
                  type="button"
                  className={`seg-btn ${theme === "system" ? "active" : ""}`}
                  onClick={() => onChangeTheme("system")}
                >
                  {tr.top.themeSystem}
                </button>
                <button
                  type="button"
                  className={`seg-btn ${theme === "light" ? "active" : ""}`}
                  onClick={() => onChangeTheme("light")}
                >
                  {tr.top.themeLight}
                </button>
                <button
                  type="button"
                  className={`seg-btn ${theme === "dark" ? "active" : ""}`}
                  onClick={() => onChangeTheme("dark")}
                >
                  {tr.top.themeDark}
                </button>
              </div>
            </div>

            <div className="list-row" style={{ flexWrap: "wrap" }}>
              <div>
                <div style={{ fontWeight: 540 }}>{tr.settings.language}</div>
                <div style={{ fontSize: 11.5, color: "var(--muted)" }}>
                  {tr.settings.languageDesc}
                </div>
              </div>
              <div className="segmented chrome">
                <button
                  type="button"
                  className={`seg-btn ${languagePref === "zh-CN" ? "active" : ""}`}
                  onClick={() => void onChangeLanguage("zh-CN")}
                >
                  简体中文
                </button>
                <button
                  type="button"
                  className={`seg-btn ${languagePref === "en" ? "active" : ""}`}
                  onClick={() => void onChangeLanguage("en")}
                >
                  English
                </button>
                <button
                  type="button"
                  className={`seg-btn ${languagePref === "auto" ? "active" : ""}`}
                  onClick={() => void onChangeLanguage("auto")}
                >
                  {tr.settings.langAuto}
                </button>
              </div>
            </div>

            <div className="list-row" style={{ flexWrap: "wrap", gap: 12 }}>
              <div style={{ flex: 1, minWidth: 240 }}>
                <div style={{ fontWeight: 540 }}>{tr.settings.resourceProfile}</div>
                <div style={{ fontSize: 11.5, color: "var(--muted)", marginTop: 2, maxWidth: "60ch" }}>
                  {tr.settings.resourceProfileDesc}
                </div>
              </div>
              <div
                className="segmented chrome"
                role="radiogroup"
                aria-label={tr.settings.resourceProfile}
              >
                {(
                  [
                    ["eco", tr.settings.resourceProfileEco],
                    ["balanced", tr.settings.resourceProfileBalanced],
                    ["fast", tr.settings.resourceProfileFast],
                  ] as const
                ).map(([id, label]) => (
                  <button
                    key={id}
                    type="button"
                    role="radio"
                    aria-checked={resourceProfile === id}
                    className={`seg-btn ${resourceProfile === id ? "active" : ""}`}
                    onClick={() => void onUpdateConfig({ resourceProfile: id })}
                  >
                    {label}
                  </button>
                ))}
              </div>
            </div>

            <div className="list-row" style={{ flexWrap: "wrap" }}>
              <div>
                <div style={{ fontWeight: 540 }}>{tr.settings.deviceName}</div>
                <div style={{ fontSize: 11.5, color: "var(--muted)" }}>
                  {tr.settings.deviceNameDesc}
                </div>
              </div>
              <input
                className="input mono"
                style={{ width: 210 }}
                value={deviceName}
                onChange={(e) => setDeviceName(e.target.value)}
                onBlur={saveGeneralIdentity}
                onKeyDown={(e) => {
                  if (e.key === "Enter") saveGeneralIdentity();
                }}
              />
            </div>

            <label className="list-row" style={{ cursor: "pointer" }}>
              <div>
                <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
                  <span style={{ fontWeight: 540 }}>{tr.settings.launchAtLogin}</span>
                  {autostart?.daemonLaunchAgentSupported && autostart.daemonLaunchAgentInstalled && (
                    <span className="pill pill-green">{tr.settings.launchAgentBadge}</span>
                  )}
                </div>
                <div style={{ fontSize: 11.5, color: "var(--muted)" }}>
                  {tr.settings.launchAtLoginDesc}
                </div>
              </div>
              <input
                type="checkbox"
                className="toggle-check"
                checked={Boolean(autostart?.appAutostartEnabled)}
                onChange={(e) => void onToggleAutostart(e.target.checked)}
              />
            </label>

            <label className="list-row" style={{ cursor: "pointer" }}>
              <div>
                <div style={{ fontWeight: 540 }}>{tr.settings.closeToTray}</div>
                <div style={{ fontSize: 11.5, color: "var(--muted)" }}>
                  {tr.settings.closeToTrayDesc}
                </div>
              </div>
              <input
                type="checkbox"
                className="toggle-check"
                checked={config?.closeToTray ?? bootstrap?.closeToTray ?? true}
                onChange={(e) => void onUpdateConfig({ closeToTray: e.target.checked })}
              />
            </label>
          </div>

          {/* Data Migration & Git Layout Export (v2 Pure Rust) */}
          <div>
            <div className="section-bar">
              <span className="section-label">{tr.migration.sectionTitle}</span>
            </div>
            <div className="list">
              <div className="list-row" style={{ flexWrap: "wrap", gap: 12 }}>
                <div style={{ flex: 1, minWidth: 240 }}>
                  <div style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: 7 }}>
                    <span style={{ fontWeight: 540 }}>{tr.migration.v1RowTitle}</span>
                    {migrationStatus?.migrated || bootstrap?.v2Migrated ? (
                      <span className="pill pill-green">{tr.migration.migratedBadge}</span>
                    ) : migrationStatus?.v1RepoExists || bootstrap?.v1RepoExists ? (
                      <span className="pill pill-amber">{tr.migration.pendingBadge}</span>
                    ) : null}
                  </div>
                  <div style={{ fontSize: 11.5, color: "var(--muted)", marginTop: 2 }}>
                    {migrationStatus?.migrated || bootstrap?.v2Migrated
                      ? tr.migration.v1RowMigrated
                      : migrationStatus?.v1RepoExists || bootstrap?.v1RepoExists
                        ? tr.migration.v1RowDetected
                        : tr.migration.v1RowClean}
                  </div>
                </div>
                {(migrationStatus?.v1RepoExists ||
                  bootstrap?.v1RepoExists ||
                  migrationStatus?.migrated) && (
                  <button
                    type="button"
                    className={`btn btn-sm ${
                      migrationStatus?.migrated || bootstrap?.v2Migrated ? "" : "btn-primary"
                    } chrome`}
                    onClick={onOpenMigrationWizard}
                  >
                    {tr.migration.openWizardBtn}
                  </button>
                )}
              </div>

              <div
                className="list-row"
                style={{ flexDirection: "column", alignItems: "stretch", gap: 10, padding: "12px 16px" }}
              >
                <div
                  style={{
                    display: "flex",
                    flexWrap: "wrap",
                    alignItems: "center",
                    justifyContent: "space-between",
                    gap: 12,
                  }}
                >
                  <div style={{ flex: 1, minWidth: 240 }}>
                    <div style={{ fontWeight: 540 }}>{tr.migration.gitExportTitle}</div>
                    <div style={{ fontSize: 11.5, color: "var(--muted)", marginTop: 2 }}>
                      {tr.migration.gitExportDesc}
                    </div>
                  </div>
                  <button
                    type="button"
                    className="btn btn-sm chrome"
                    disabled={exportingGit}
                    onClick={() => void handleExportGitLayout()}
                  >
                    <IconFolder size={12} />
                    <span>
                      {exportingGit
                        ? tr.migration.gitExportingBtn
                        : tr.migration.gitExportBtn}
                    </span>
                  </button>
                </div>

                {gitExportResult && (
                  <div className="notice-box notice-green">
                    <IconCheck size={14} />
                    <div
                      style={{
                        display: "flex",
                        flexDirection: "column",
                        gap: 4,
                        flex: 1,
                        minWidth: 0,
                      }}
                    >
                      <div className="tabular" style={{ fontWeight: 560 }}>
                        {tr.migration.gitExportSummary(
                          gitExportResult.projectsExported,
                          gitExportResult.sessionsExported,
                          gitExportResult.headsExported,
                          gitExportResult.turnsExported,
                          gitExportResult.artifactsExported,
                        )}
                      </div>
                      <div className="mono selectable truncate" style={{ fontSize: 11.5 }}>
                        {shortenHomePath(gitExportResult.outDir)}
                      </div>
                      {gitExportResult.skippedUnhydrated > 0 && (
                        <div style={{ fontSize: 11.5, color: "var(--muted)" }}>
                          {tr.migration.gitExportSkippedUnhydrated(
                            gitExportResult.skippedUnhydrated,
                          )}
                        </div>
                      )}
                      <div>
                        <button
                          type="button"
                          className="btn-link chrome"
                          style={{ paddingLeft: 0 }}
                          onClick={() =>
                            void humaApi
                              .revealInFileManager(gitExportResult.outDir)
                              .catch((err) => onNotify(formatIpcError(err), "error"))
                          }
                        >
                          <IconFolder size={11} />
                          <span>{tr.migration.revealExportBtn}</span>
                        </button>
                      </div>
                    </div>
                  </div>
                )}
              </div>

              {/* Plan C (v2.1.0): Lossless Local Snapshot Coalescing & Orphan CAS Cleanup */}
              <div
                className="list-row"
                style={{
                  flexDirection: "column",
                  alignItems: "stretch",
                  gap: 10,
                  padding: "12px 16px",
                }}
              >
                <div
                  style={{
                    display: "flex",
                    flexWrap: "wrap",
                    alignItems: "center",
                    justifyContent: "space-between",
                    gap: 12,
                  }}
                >
                  <div style={{ flex: 1, minWidth: 240 }}>
                    <div style={{ fontWeight: 540 }}>{tr.migration.localOptimizeTitle}</div>
                    <div style={{ fontSize: 11.5, color: "var(--muted)", marginTop: 2 }}>
                      {tr.migration.localOptimizeDesc}
                    </div>
                  </div>
                  <div
                    style={{
                      display: "flex",
                      flexWrap: "wrap",
                      alignItems: "center",
                      gap: 8,
                      flexShrink: 0,
                    }}
                  >
                    <button
                      type="button"
                      className="btn btn-sm chrome"
                      disabled={localCoalesceBusy !== null}
                      onClick={() => void handleCompactLocalStorage(true)}
                    >
                      <IconSliders size={12} />
                      <span>
                        {localCoalesceBusy === "preview"
                          ? tr.migration.localOptimizePreviewingBtn
                          : tr.migration.localOptimizePreviewBtn}
                      </span>
                    </button>
                    {canConfirmLocalCoalesce && (
                      <button
                        type="button"
                        className="btn btn-sm btn-primary chrome"
                        disabled={localCoalesceBusy !== null}
                        onClick={() => void handleCompactLocalStorage(false)}
                      >
                        <IconCheck size={12} />
                        <span>
                          {localCoalesceBusy === "apply"
                            ? tr.migration.localOptimizeRunningBtn
                            : tr.migration.localOptimizeConfirmBtn}
                        </span>
                      </button>
                    )}
                  </div>
                </div>

                {localCoalesceResult && (
                  <div
                    className={`notice-box ${
                      localCoalesceResult.dryRun && localCoalesceHasReclaimable
                        ? "quota-preview-box"
                        : "notice-green"
                    }`}
                  >
                    {localCoalesceResult.dryRun && localCoalesceHasReclaimable ? (
                      <IconSliders size={14} />
                    ) : (
                      <IconCheck size={14} />
                    )}
                    <div
                      style={{
                        display: "flex",
                        flexDirection: "column",
                        gap: 4,
                        flex: 1,
                        minWidth: 0,
                      }}
                    >
                      {!localCoalesceHasReclaimable ? (
                        <div style={{ fontWeight: 540 }}>
                          {tr.migration.localOptimizeNothingNote}
                        </div>
                      ) : (
                        <>
                          <div style={{ fontWeight: 580 }}>
                            {localCoalesceResult.dryRun
                              ? tr.migration.localOptimizePreviewTitle
                              : tr.migration.localOptimizeDoneTitle}
                          </div>
                          <div className="quota-breakdown tabular">
                            <span>
                              {tr.migration.localOptimizeSnapshotsStat(
                                localCoalesceResult.snapshotsRemoved,
                                localCoalesceResult.identicalSnapshotsRemoved,
                              )}
                            </span>
                            <span className="quota-sep" aria-hidden="true">
                              ·
                            </span>
                            <span>
                              {tr.migration.localOptimizeOutboxStat(
                                localCoalesceResult.outboxEventsPruned,
                              )}
                            </span>
                            <span className="quota-sep" aria-hidden="true">
                              ·
                            </span>
                            <span>
                              {localCoalesceResult.dryRun
                                ? tr.migration.localOptimizeOrphansStat(
                                    localCoalesceResult.orphanPacksRemoved,
                                    localCoalesceResult.orphanChunksRemoved,
                                    formatQuotaBytes(localCoalesceResult.bytesReclaimed),
                                  )
                                : tr.migration.localOptimizeOrphansDoneStat(
                                    localCoalesceResult.orphanPacksRemoved,
                                    localCoalesceResult.orphanChunksRemoved,
                                    formatQuotaBytes(localCoalesceResult.bytesReclaimed),
                                  )}
                            </span>
                          </div>
                          <div style={{ fontSize: 11.5, color: "var(--muted)" }}>
                            {tr.migration.localOptimizeSafetyNote}
                          </div>
                        </>
                      )}
                    </div>
                  </div>
                )}
              </div>
            </div>
          </div>

          <div className="list">
            <div className="list-row" style={{ flexWrap: "wrap", gap: 12 }}>
              <div style={{ flex: 1, minWidth: 240 }}>
                <div style={{ fontWeight: 540 }}>{tr.settings.uninstallTitle}</div>
                <div style={{ fontSize: 11.5, color: "var(--muted)", marginTop: 2 }}>
                  {tr.settings.uninstallDesc}
                </div>
              </div>
              <button
                type="button"
                className="btn btn-sm btn-danger chrome"
                onClick={openUninstallModal}
              >
                {tr.settings.uninstallTriggerBtn}
              </button>
            </div>
          </div>
          </div>
        )}

        {/* Tab 2: Sync & Daemon */}
        {tab === "daemon" && (
          <div style={{ display: "flex", flexDirection: "column", gap: 16 }}>
            <div className="list">
              <label className="list-row" style={{ cursor: "pointer" }}>
                <div>
                  <div style={{ fontWeight: 540 }}>{tr.settings.autoSync}</div>
                  <div style={{ fontSize: 11.5, color: "var(--muted)" }}>
                    {tr.settings.autoSyncDesc}
                  </div>
                </div>
                <input
                  type="checkbox"
                  className="toggle-check"
                  checked={Boolean(config?.autoSync)}
                  onChange={(e) => void onUpdateConfig({ autoSync: e.target.checked })}
                />
              </label>

              <div className="list-row" style={{ flexWrap: "wrap" }}>
                <div style={{ fontWeight: 540 }}>{tr.settings.idleDelay}</div>
                <div style={{ display: "flex", alignItems: "center", gap: 10 }}>
                  <input
                    type="range"
                    min={15}
                    max={180}
                    step={15}
                    value={idleDelay}
                    style={{ width: 150, accentColor: "var(--accent)" }}
                    onChange={(e) => setIdleDelay(Number(e.target.value))}
                    onMouseUp={() => void onUpdateConfig({ idleSeconds: idleDelay })}
                    onTouchEnd={() => void onUpdateConfig({ idleSeconds: idleDelay })}
                  />
                  <span
                    className="mono tabular"
                    style={{ width: 42, textAlign: "right", fontSize: 12 }}
                  >
                    {idleDelay}
                    {tr.settings.seconds}
                  </span>
                </div>
              </div>

              <div className="list-row" style={{ flexWrap: "wrap" }}>
                <div style={{ fontWeight: 540 }}>{tr.settings.pollInterval}</div>
                <div style={{ display: "flex", alignItems: "center", gap: 10 }}>
                  <input
                    type="range"
                    min={5}
                    max={60}
                    step={5}
                    value={pollInterval}
                    style={{ width: 150, accentColor: "var(--accent)" }}
                    onChange={(e) => setPollInterval(Number(e.target.value))}
                    onMouseUp={() => void onUpdateConfig({ intervalSeconds: pollInterval })}
                    onTouchEnd={() => void onUpdateConfig({ intervalSeconds: pollInterval })}
                  />
                  <span
                    className="mono tabular"
                    style={{ width: 42, textAlign: "right", fontSize: 12 }}
                  >
                    {pollInterval}
                    {tr.settings.seconds}
                  </span>
                </div>
              </div>

              <div className="list-row" style={{ flexWrap: "wrap" }}>
                <div style={{ fontWeight: 540 }}>{tr.settings.humaHome}</div>
                <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
                  <span
                    className="mono selectable"
                    style={{ fontSize: 12, color: "var(--muted)" }}
                  >
                    {displayHumaHome}
                  </span>
                  <button
                    type="button"
                    className="btn btn-sm chrome"
                    onClick={() =>
                      void humaApi
                        .revealInFileManager(bootstrap?.humaHome ?? "~/.huma")
                        .catch((err) => onNotify(formatIpcError(err), "error"))
                    }
                  >
                    <IconFolder size={12} />
                    <span>{tr.settings.revealFolder}</span>
                  </button>
                </div>
              </div>
            </div>

            <div>
              <div className="section-bar">
                <span className="section-label">{tr.settings.daemonLogTitle}</span>
                <div style={{ display: "flex", alignItems: "center", gap: 10 }}>
                  <button
                    type="button"
                    className="btn-link chrome"
                    onClick={() => void loadLogs()}
                    disabled={loadingLogs}
                  >
                    {tr.settings.refreshLog}
                  </button>
                  <button
                    type="button"
                    className="btn-link chrome"
                    onClick={() => onCopyText((daemonLogs?.lines ?? []).join("\n"))}
                  >
                    {tr.settings.copyLog}
                  </button>
                </div>
              </div>
              <pre className="log-box selectable">
                {daemonLogs && daemonLogs.lines.length > 0
                  ? daemonLogs.lines.join("\n")
                  : tr.settings.noLogs}
              </pre>
            </div>
          </div>
        )}

        {/* Tab 3: Agents */}
        {tab === "agents" && (
          <div style={{ display: "flex", flexDirection: "column", gap: 14 }}>
            <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: 10 }}>
              <span style={{ fontSize: 12, color: "var(--muted)" }}>{tr.settings.agentsDesc}</span>
              <button
                type="button"
                className="btn btn-sm chrome"
                onClick={() => void onRescanHarnesses()}
              >
                {tr.settings.rescanAgents}
              </button>
            </div>

            {detectedAgents.length === 0 ? (
              <div className="list">
                <div className="list-row" style={{ color: "var(--muted)", fontSize: 12 }}>
                  {tr.settings.noDetectedAgents}
                </div>
              </div>
            ) : (
              <>
                {connectedAgents.length > 0 && (
                  <div>
                    <div className="section-bar">
                      <span className="section-label tabular">
                        {tr.agents.connectedHeading} ({connectedAgents.length})
                      </span>
                    </div>
                    <div className="list">
                      {connectedAgents.map((agent) => {
                        const vis = getHarnessMeta(agent.harness);
                        const name = agent.displayName || vis.displayName;
                        const count = sessionCountsByHarness[agent.harness] ?? 0;
                        const pathTip = agent.dataDir
                          ? shortenHomePath(agent.dataDir, bootstrap?.humaHome)
                          : undefined;
                        return (
                          <div
                            key={agent.harness}
                            className="list-row agent-connect-row"
                            title={pathTip}
                          >
                            <div className="agent-connect-main">
                              <AgentIcon harness={agent.harness} variant="badge" size={20} />
                              <div className="agent-connect-copy">
                                <div className="agent-connect-name truncate">{name}</div>
                                <div className="agent-connect-status tabular">
                                  <span
                                    className="status-dot green"
                                    style={{ width: 6, height: 6 }}
                                  />
                                  <span className="truncate">
                                    {tr.agents.connectedStatus(count)}
                                  </span>
                                </div>
                              </div>
                            </div>
                            <button
                              type="button"
                              role="switch"
                              aria-checked={true}
                              aria-label={name}
                              className="mac-switch on chrome"
                              onClick={() => void onToggleHarness(agent.harness, false)}
                            >
                              <span className="mac-switch-thumb" />
                            </button>
                          </div>
                        );
                      })}
                    </div>
                  </div>
                )}

                {disconnectedAgents.length > 0 && (
                  <div>
                    <div className="section-bar">
                      <span className="section-label tabular">
                        {tr.agents.disconnectedHeading} ({disconnectedAgents.length})
                      </span>
                    </div>
                    <div className="list">
                      {disconnectedAgents.map((agent) => {
                        const vis = getHarnessMeta(agent.harness);
                        const name = agent.displayName || vis.displayName;
                        const pathTip = agent.dataDir
                          ? shortenHomePath(agent.dataDir, bootstrap?.humaHome)
                          : undefined;
                        return (
                          <div
                            key={agent.harness}
                            className="list-row agent-connect-row disconnected"
                            title={pathTip}
                          >
                            <div className="agent-connect-main">
                              <AgentIcon harness={agent.harness} variant="badge" size={20} />
                              <div className="agent-connect-copy">
                                <div className="agent-connect-name truncate">{name}</div>
                                <div className="agent-connect-status">
                                  <span
                                    className="status-dot muted"
                                    style={{ width: 6, height: 6 }}
                                  />
                                  <span className="truncate">{tr.agents.disconnectedStatus}</span>
                                </div>
                              </div>
                            </div>
                            <button
                              type="button"
                              role="switch"
                              aria-checked={false}
                              aria-label={name}
                              className="mac-switch chrome"
                              onClick={() => void onToggleHarness(agent.harness, true)}
                            >
                              <span className="mac-switch-thumb" />
                            </button>
                          </div>
                        );
                      })}
                    </div>
                  </div>
                )}
              </>
            )}

            {otherSupportedAgents.length > 0 && (
              <div className="list">
                <button
                  type="button"
                  className="list-row list-row-btn disclosure-row chrome"
                  aria-expanded={showOtherAgents}
                  onClick={() => setShowOtherAgents((prev) => !prev)}
                >
                  <span style={{ display: "inline-flex", alignItems: "center", gap: 7, minWidth: 0 }}>
                    {showOtherAgents ? (
                      <IconChevronDown size={12} />
                    ) : (
                      <IconChevronRight size={12} />
                    )}
                    <span className="tabular">
                      {showOtherAgents
                        ? tr.settings.hideOtherSupportedAgents(otherSupportedAgents.length)
                        : tr.settings.showOtherSupportedAgents(otherSupportedAgents.length)}
                    </span>
                  </span>
                </button>

                {showOtherAgents &&
                  otherSupportedAgents.map((agent) => {
                    const vis = getHarnessMeta(agent.harness);
                    const pathTip = agent.dataDir
                      ? shortenHomePath(agent.dataDir, bootstrap?.humaHome)
                      : undefined;
                    return (
                      <div
                        key={agent.harness}
                        className="list-row agent-row-compact disclosure-item"
                        title={pathTip}
                      >
                        <div style={{ display: "flex", alignItems: "center", gap: 10, minWidth: 0 }}>
                          <AgentIcon harness={agent.harness} variant="badge" />
                          <span className="truncate" style={{ fontWeight: 500, color: "var(--fg-2)" }}>
                            {agent.displayName || vis.displayName}
                          </span>
                        </div>
                        <span className="pill">{tr.overview.notDetected}</span>
                      </div>
                    );
                  })}
              </div>
            )}

            <div className="list">
              <div className="list-row" style={{ flexWrap: "wrap" }}>
                <div>
                  <div style={{ fontWeight: 540 }}>{tr.settings.agySkill}</div>
                  <div style={{ fontSize: 11.5, color: "var(--muted)" }}>
                    {tr.settings.agySkillDesc}
                  </div>
                </div>
                <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
                  <button
                    type="button"
                    className="btn btn-sm chrome"
                    onClick={() => void onSetupAntigravitySkill(false)}
                  >
                    {tr.settings.agySkillInstall}
                  </button>
                  <button
                    type="button"
                    className="btn btn-sm btn-danger chrome"
                    onClick={() => void onSetupAntigravitySkill(true)}
                  >
                    {tr.settings.agySkillUninstall}
                  </button>
                </div>
              </div>
            </div>
          </div>
        )}

        {/* Tab 4: Permissions & Privacy */}
        {tab === "permissions" && (
          <div style={{ display: "flex", flexDirection: "column", gap: 16 }}>
            <div className="list">
              {isMac && (
                <div className="list-row" style={{ flexWrap: "wrap", alignItems: "flex-start", padding: "12px 14px" }}>
                  <div style={{ flex: 1, minWidth: 260 }}>
                    <div style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: 8 }}>
                      <span style={{ fontWeight: 540 }}>{tr.permissions.settingsFdaTitle}</span>
                      <span className={`pill ${fdaGranted ? "pill-green" : ""}`}>
                        <span
                          className={`status-dot ${fdaGranted ? "green" : "muted"}`}
                          style={{ width: 6, height: 6 }}
                        />
                        <span>
                          {fdaGranted
                            ? tr.onboardingModal.fdaGranted
                            : tr.onboardingModal.fdaNotGranted}
                        </span>
                      </span>
                    </div>
                    <div style={{ fontSize: 11.5, color: "var(--muted)", marginTop: 4, maxWidth: "66ch" }}>
                      {tr.permissions.settingsFdaDesc}
                    </div>
                  </div>
                  <div style={{ display: "flex", alignItems: "center", gap: 8, flexShrink: 0 }}>
                    <button
                      type="button"
                      className="btn btn-sm chrome"
                      onClick={() => void onRefreshPermissions()}
                      disabled={checkingPermissions}
                    >
                      <IconSync size={11} className={checkingPermissions ? "spin" : undefined} />
                      <span>{tr.permissions.recheck}</span>
                    </button>
                    <button
                      type="button"
                      className={`btn btn-sm ${fdaGranted ? "" : "btn-primary"} chrome`}
                      onClick={() => void onOpenPermissionSettings("fullDiskAccess")}
                    >
                      <IconExternalLink size={11} />
                      <span>{tr.permissions.openSystemSettings}</span>
                    </button>
                  </div>
                </div>
              )}

              <div className="list-row" style={{ flexWrap: "wrap" }}>
                <div style={{ flex: 1, minWidth: 240 }}>
                  <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
                    <span style={{ fontWeight: 540 }}>{tr.permissions.loginItemsTitle}</span>
                    {autostart?.daemonLaunchAgentSupported && autostart.daemonLaunchAgentInstalled && (
                      <span className="pill pill-green">{tr.settings.launchAgentBadge}</span>
                    )}
                  </div>
                  <div style={{ fontSize: 11.5, color: "var(--muted)", marginTop: 2 }}>
                    {tr.permissions.loginItemsDesc}
                  </div>
                </div>
                <div style={{ display: "flex", alignItems: "center", gap: 10 }}>
                  {isMac && (
                    <button
                      type="button"
                      className="btn btn-sm chrome"
                      onClick={() => void onOpenPermissionSettings("loginItems")}
                    >
                      <IconExternalLink size={11} />
                      <span>{tr.permissions.openLoginItems}</span>
                    </button>
                  )}
                  <input
                    type="checkbox"
                    className="toggle-check"
                    aria-label={tr.permissions.loginItemsTitle}
                    checked={Boolean(autostart?.appAutostartEnabled)}
                    onChange={(e) => void onToggleAutostart(e.target.checked)}
                  />
                </div>
              </div>
            </div>

            {/* Local Directory Readability Audit */}
            <div>
              <div className="section-bar">
                <span className="section-label">{tr.permissions.auditHeading}</span>
                <div style={{ display: "flex", alignItems: "center", gap: 10 }}>
                  {permissions && (
                    <span className="section-hint tabular">
                      {tr.permissions.auditSummary(
                        dirAudit.readable,
                        dirAudit.denied,
                        showNotFoundDirs ? dirAudit.notFound : 0,
                      )}
                    </span>
                  )}
                  <button
                    type="button"
                    className="btn-link chrome"
                    onClick={() => void onRefreshPermissions()}
                    disabled={checkingPermissions}
                  >
                    {tr.permissions.recheck}
                  </button>
                </div>
              </div>

              <div className="list">
                {!permissions ? (
                  <div className="list-row" style={{ color: "var(--muted)", fontSize: 12 }}>
                    {tr.permissions.auditChecking}
                  </div>
                ) : activeAuditDirs.length === 0 && notFoundAuditDirs.length === 0 ? (
                  <div className="list-row" style={{ color: "var(--muted)", fontSize: 12 }}>
                    {tr.permissions.auditEmpty}
                  </div>
                ) : (
                  <>
                    {(showNotFoundDirs
                      ? [...activeAuditDirs, ...notFoundAuditDirs]
                      : activeAuditDirs
                    ).map((entry) => {
                      const iconTarget = resolveAuditEntryHarness(entry.id, entry.label);
                      const shortPath = shortenHomePath(entry.path, bootstrap?.humaHome);
                      return (
                        <div key={entry.id} className="list-row" style={{ flexWrap: "wrap" }}>
                          <div style={{ display: "flex", alignItems: "center", gap: 10, minWidth: 0, flex: 1 }}>
                            <span
                              style={{
                                display: "inline-flex",
                                alignItems: "center",
                                justifyContent: "center",
                                width: 20,
                                height: 20,
                                flexShrink: 0,
                                color: "var(--fg-2)",
                              }}
                              aria-hidden="true"
                            >
                              {iconTarget === "huma" ? (
                                <span className="huma-inline-mark huma-inline-mark-sm" aria-hidden="true">
                                  <HumaBirdMark size={14} />
                                </span>
                              ) : iconTarget ? (
                                <AgentIcon harness={iconTarget} variant="bare" size={16} />
                              ) : (
                                <IconFolder size={14} />
                              )}
                            </span>
                            <div style={{ minWidth: 0, flex: 1 }}>
                              <div style={{ fontWeight: 540 }}>{entry.label}</div>
                              <div
                                className="mono selectable truncate"
                                style={{ fontSize: 11.5, color: "var(--muted)" }}
                              >
                                {shortPath}
                              </div>
                            </div>
                          </div>
                          <span
                            className={`pill ${
                              entry.status === "readable"
                                ? "pill-green"
                                : entry.status === "permission_denied"
                                  ? "pill-amber"
                                  : ""
                            }`}
                          >
                            {entry.status === "readable"
                              ? tr.permissions.statusReadable
                              : entry.status === "permission_denied"
                                ? tr.permissions.statusDenied
                                : tr.permissions.statusNotFound}
                          </span>
                        </div>
                      );
                    })}

                    {notFoundAuditDirs.length > 0 && (
                      <button
                        type="button"
                        className="list-row list-row-btn disclosure-row chrome"
                        aria-expanded={showNotFoundDirs}
                        onClick={() => setShowNotFoundDirs((prev) => !prev)}
                      >
                        <span style={{ display: "inline-flex", alignItems: "center", gap: 7 }}>
                          {showNotFoundDirs ? (
                            <IconChevronDown size={12} />
                          ) : (
                            <IconChevronRight size={12} />
                          )}
                          <span className="tabular">
                            {showNotFoundDirs
                              ? tr.permissions.hideNotFoundDirs(notFoundAuditDirs.length)
                              : tr.permissions.showNotFoundDirs(notFoundAuditDirs.length)}
                          </span>
                        </span>
                      </button>
                    )}
                  </>
                )}
              </div>
            </div>

            {/* Least-Privilege & Onboarding Reset */}
            <div className="list">
              <div className="list-row" style={{ flexWrap: "wrap", alignItems: "flex-start", padding: "12px 14px" }}>
                <div style={{ display: "flex", alignItems: "flex-start", gap: 10, flex: 1, minWidth: 260 }}>
                  <span style={{ color: "var(--green)", display: "inline-flex", marginTop: 2 }}>
                    <IconShieldCheck size={15} />
                  </span>
                  <div style={{ minWidth: 0 }}>
                    <div style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: 8 }}>
                      <span style={{ fontWeight: 540 }}>{tr.permissions.guaranteeTitle}</span>
                      {(permissions?.requestedAuxiliaryPermissions.length ?? 0) === 0 && (
                        <span className="pill pill-green tabular">{tr.permissions.zeroAuxBadge}</span>
                      )}
                    </div>
                    <div style={{ fontSize: 11.5, color: "var(--muted)", marginTop: 4, maxWidth: "66ch" }}>
                      {tr.permissions.guaranteeDesc}
                    </div>
                  </div>
                </div>
                {isMac && (
                  <button
                    type="button"
                    className="btn btn-sm chrome"
                    onClick={() => void onOpenPermissionSettings("privacySecurity")}
                  >
                    <IconExternalLink size={11} />
                    <span>{tr.permissions.openPrivacySecurity}</span>
                  </button>
                )}
              </div>

              <div className="list-row" style={{ flexWrap: "wrap" }}>
                <div>
                  <div style={{ fontWeight: 540 }}>{tr.permissions.reopenOnboardingTitle}</div>
                  <div style={{ fontSize: 11.5, color: "var(--muted)" }}>
                    {tr.permissions.reopenOnboardingDesc}
                  </div>
                </div>
                <button
                  type="button"
                  className="btn btn-sm chrome"
                  onClick={() => void onReopenOnboarding()}
                >
                  {tr.permissions.reopenOnboardingBtn}
                </button>
              </div>
            </div>
          </div>
        )}

        {/* Tab 5: Updates & About */}
        {tab === "updates" && (
          <div className="list">
            <div className="list-row" style={{ padding: "14px 16px", flexWrap: "wrap" }}>
              <div style={{ display: "flex", alignItems: "center", gap: 12 }}>
                <span className="huma-inline-mark huma-inline-mark-lg" aria-hidden="true">
                  <HumaBirdMark size={24} />
                </span>
                <div>
                  <div style={{ fontSize: 14, fontWeight: 600 }}>
                    Huma Desktop{" "}
                    <span
                      className="mono tabular"
                      style={{ fontSize: 12, fontWeight: 450, color: "var(--muted)" }}
                    >
                      v{currentVersion}
                    </span>
                  </div>
                  <div className="tabular" style={{ fontSize: 12, color: "var(--muted)", marginTop: 2 }}>
                    {updatePhase === "checking" ? (
                      tr.settings.checking
                    ) : updatePhase === "readyToRestart" && updateState?.latestVersion ? (
                      <span style={{ color: "var(--green)" }}>
                        {tr.settings.updateReadyInline(updateState.latestVersion)}
                      </span>
                    ) : (updatePhase === "downloading" ||
                        updatePhase === "reconnecting" ||
                        updatePhase === "verifying" ||
                        updatePhase === "unpacking") &&
                      updateState?.latestVersion ? (
                      <span>
                        v{updateState.latestVersion} ·{" "}
                        {updateState.totalBytes
                          ? `${Math.round(((updateState.bytesDownloaded ?? 0) / updateState.totalBytes) * 100)}%`
                          : "…"}
                        {updateState.bytesPerSecond
                          ? ` · ${formatSpeed(updateState.bytesPerSecond)}`
                          : ""}
                      </span>
                    ) : updatePhase === "available" && updateState?.latestVersion ? (
                      <span style={{ color: "var(--accent)" }}>
                        {tr.settings.updateAvailInline(
                          updateState.latestVersion,
                          updateState.assetSizeBytes
                            ? formatBytes(updateState.assetSizeBytes)
                            : "",
                        )}
                      </span>
                    ) : updatePhase === "error" && updateState?.error ? (
                      <span style={{ color: "var(--red)" }}>
                        {tr.settings.updateErrInline(updateState.error)}
                      </span>
                    ) : (
                      tr.settings.upToDate
                    )}
                  </div>
                </div>
              </div>

              <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
                {(updatePhase === "available" ||
                  updatePhase === "downloading" ||
                  updatePhase === "reconnecting" ||
                  updatePhase === "verifying" ||
                  updatePhase === "unpacking" ||
                  updatePhase === "readyToRestart") && (
                  <button
                    type="button"
                    className="btn btn-primary chrome"
                    onClick={onOpenUpdateModal}
                  >
                    {updatePhase === "readyToRestart"
                      ? tr.updateModal.restartNow
                      : updatePhase === "available"
                        ? tr.updateModal.downloadInstall
                        : tr.settings.viewProgress}
                  </button>
                )}
                <button
                  type="button"
                  className="btn chrome"
                  onClick={() => void onCheckUpdates()}
                  disabled={updatePhase === "checking"}
                >
                  {updatePhase === "checking" ? tr.settings.checking : tr.settings.checkUpdate}
                </button>
              </div>
            </div>

            <div className="list-row" style={{ flexWrap: "wrap" }}>
              <div style={{ fontWeight: 540 }}>{tr.settings.autoCheck}</div>
              <div style={{ display: "flex", alignItems: "center", gap: 10 }}>
                <select
                  className="select select-sm"
                  value={String(checkIntervalHours)}
                  onChange={(e) =>
                    void onUpdateConfig({
                      update: {
                        ...(config?.update ?? {}),
                        checkIntervalHours: Number(e.target.value),
                      },
                    })
                  }
                >
                  <option value="1">1h</option>
                  <option value="6">6h</option>
                  <option value="24">24h</option>
                </select>
                <input
                  type="checkbox"
                  className="toggle-check"
                  checked={config?.update?.autoCheck ?? true}
                  onChange={(e) =>
                    void onUpdateConfig({
                      update: {
                        ...(config?.update ?? {}),
                        autoCheck: e.target.checked,
                      },
                    })
                  }
                />
              </div>
            </div>

            <label className="list-row" style={{ cursor: "pointer" }}>
              <div>
                <div style={{ fontWeight: 540 }}>{tr.settings.autoDownload}</div>
                <div style={{ fontSize: 11.5, color: "var(--muted)" }}>
                  {tr.settings.autoDownloadDesc}
                </div>
              </div>
              <input
                type="checkbox"
                className="toggle-check"
                checked={config?.update?.autoDownload ?? true}
                onChange={(e) =>
                  void onUpdateConfig({
                    update: {
                      ...(config?.update ?? {}),
                      autoDownload: e.target.checked,
                    },
                  })
                }
              />
            </label>

            <div
              className="list-row"
              style={{ flexDirection: "column", alignItems: "stretch", gap: 6, padding: "11px 14px" }}
            >
              <div>
                <div style={{ fontWeight: 540 }}>{tr.settings.mirrorLabel}</div>
                <div style={{ fontSize: 11.5, color: "var(--muted)" }}>
                  {tr.settings.mirrorDesc}
                </div>
              </div>
              <input
                className="input mono"
                value={mirror}
                onChange={(e) => setMirror(e.target.value)}
                onBlur={saveUpdateNetwork}
                placeholder="https://gh-proxy.example.com/"
              />
            </div>

            <div
              className="list-row"
              style={{ flexDirection: "column", alignItems: "stretch", gap: 6, padding: "11px 14px" }}
            >
              <div>
                <div style={{ fontWeight: 540 }}>{tr.settings.proxyLabel}</div>
                <div style={{ fontSize: 11.5, color: "var(--muted)" }}>
                  {tr.settings.proxyDesc}
                </div>
              </div>
              <input
                className="input mono"
                value={proxy}
                onChange={(e) => setProxy(e.target.value)}
                onBlur={saveUpdateNetwork}
                placeholder="http://127.0.0.1:7890"
              />
            </div>

            <div className="list-row" style={{ flexWrap: "wrap", fontSize: 12, color: "var(--muted)" }}>
              <div style={{ display: "flex", alignItems: "center", gap: 7, flex: 1, minWidth: 220 }}>
                <span style={{ color: "var(--green)", display: "inline-flex" }}>
                  <IconLock size={13} />
                </span>
                <span>{tr.settings.trustNote}</span>
              </div>
              <button
                type="button"
                className="btn-link chrome"
                onClick={() =>
                  void humaApi
                    .openExternalUrl(
                      updateState?.releaseUrl ?? "https://github.com/langchou/huma/releases",
                    )
                    .catch((err) => onNotify(formatIpcError(err), "error"))
                }
              >
                {tr.settings.viewRelease}
              </button>
            </div>
          </div>
        )}
      </div>

      {/* Bento Uninstall Confirmation Modal */}
      {uninstallOpen && (
        <div
          className="modal-backdrop"
          role="presentation"
          onClick={(e) => {
            if (e.target === e.currentTarget && !uninstalling && !uninstallExecResult?.started) {
              setUninstallOpen(false);
            }
          }}
        >
          <div
            className="uninstall-modal"
            role="dialog"
            aria-modal="true"
            aria-labelledby="uninstall-modal-title"
          >
            <div className="update-modal-header">
              <div className="update-modal-title-wrap">
                <h2 id="uninstall-modal-title" className="update-modal-title">
                  {tr.settings.uninstallModalTitle}
                </h2>
              </div>
              <button
                type="button"
                className="icon-btn plain chrome"
                aria-label={tr.settings.uninstallCancelBtn}
                disabled={uninstalling || Boolean(uninstallExecResult?.started)}
                onClick={() => setUninstallOpen(false)}
              >
                <IconX size={11} />
              </button>
            </div>

            <div className="update-modal-body">
              <p className="uninstall-modal-desc">{tr.settings.uninstallModalDesc}</p>

              {/* Uninstall Options */}
              <div className="onboard-section-list">
                <label className="onboard-row uninstall-opt-row">
                  <div className="uninstall-opt-copy">
                    <div style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: 7 }}>
                      <span className="onboard-row-title">{tr.settings.uninstallPurgeDataLabel}</span>
                      {uninstallPreview && uninstallPreview.dataSizeBytes > 0 && (
                        <span className="pill tabular">
                          {formatBytes(uninstallPreview.dataSizeBytes)}
                        </span>
                      )}
                    </div>
                    <div className="onboard-row-sub">{tr.settings.uninstallPurgeDataSafeHint}</div>
                  </div>
                  <input
                    type="checkbox"
                    className="toggle-check"
                    checked={uninstallPurgeData}
                    disabled={uninstalling || Boolean(uninstallExecResult?.started)}
                    onChange={(e) => setUninstallPurgeData(e.target.checked)}
                  />
                </label>
              </div>

              {uninstallPurgeData && (
                <div className="notice-box notice-red" role="alert">
                  <IconAlert size={14} />
                  <span>{tr.settings.uninstallPurgeDataWarning}</span>
                </div>
              )}

              {/* Live Preview Plan */}
              <div className="uninstall-preview-section">
                <div className="section-bar" style={{ marginBottom: 6 }}>
                  <span className="section-label">{tr.settings.uninstallPreviewHeading}</span>
                  {uninstallPreview && uninstallPreview.dataSizeBytes > 0 && (
                    <span className="pill tabular">
                      {tr.settings.uninstallLocalDataBadge(
                        formatBytes(uninstallPreview.dataSizeBytes),
                      )}
                    </span>
                  )}
                </div>

                {uninstallPreviewError ? (
                  <div className="notice-box notice-red" role="alert">
                    <IconAlert size={14} />
                    <span>{uninstallPreviewError}</span>
                  </div>
                ) : loadingUninstallPreview && !uninstallPreview ? (
                  <div className="onboard-section-list">
                    <div className="onboard-row" style={{ color: "var(--muted)", fontSize: 12 }}>
                      <span style={{ display: "inline-flex", alignItems: "center", gap: 8 }}>
                        <IconSync size={12} className="spin" />
                        <span>{tr.settings.uninstallLoadingPreview}</span>
                      </span>
                    </div>
                  </div>
                ) : uninstallPreview && uninstallPreview.items.length > 0 ? (
                  <div className="onboard-section-list uninstall-plan-list">
                    {uninstallPreview.items.map((item, idx) => {
                      const shortPath = shortenHomePath(
                        item.path,
                        uninstallPreview.humaHome || bootstrap?.humaHome,
                      );
                      const kindLabel =
                        tr.settings.uninstallKindLabels[item.kind] ?? item.kind;
                      return (
                        <div
                          key={`${item.kind}-${item.path}-${idx}`}
                          className={`onboard-row uninstall-plan-row ${
                            item.exists ? "" : "missing"
                          }`}
                        >
                          <div className="uninstall-plan-main">
                            <div className="uninstall-plan-head">
                              <span
                                className={`pill ${item.kind === "data" ? "pill-red" : ""}`}
                              >
                                {kindLabel}
                              </span>
                              <span className="uninstall-plan-label truncate">{item.label}</span>
                            </div>
                            <div
                              className="mono truncate uninstall-plan-path selectable"
                              title={shortPath}
                            >
                              {shortPath}
                            </div>
                          </div>
                          <span
                            className={`uninstall-plan-status ${
                              item.exists ? "exists" : "missing"
                            }`}
                          >
                            {item.exists
                              ? tr.settings.uninstallItemFound
                              : tr.settings.uninstallItemMissing}
                          </span>
                        </div>
                      );
                    })}
                  </div>
                ) : (
                  <div className="onboard-section-list">
                    <div className="onboard-row" style={{ color: "var(--muted)", fontSize: 12 }}>
                      {tr.settings.uninstallPreviewEmpty}
                    </div>
                  </div>
                )}
              </div>

              {uninstallExecError && (
                <div className="notice-box notice-red" role="alert">
                  <IconAlert size={14} />
                  <span>{uninstallExecError}</span>
                </div>
              )}

              {uninstallExecResult?.started && (
                <div className="notice-box notice-neutral" role="status">
                  <IconSync size={14} className="spin" />
                  <span>{tr.settings.uninstallStartedNotice}</span>
                </div>
              )}
            </div>

            <div className="update-modal-footer">
              <span style={{ fontSize: 11.5, color: "var(--muted)" }}>
                {tr.settings.uninstallRemoteSafeNote}
              </span>
              <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
                <button
                  type="button"
                  className="btn chrome"
                  disabled={uninstalling || Boolean(uninstallExecResult?.started)}
                  onClick={() => setUninstallOpen(false)}
                >
                  {tr.settings.uninstallCancelBtn}
                </button>
                <button
                  type="button"
                  className="btn btn-danger-solid chrome"
                  disabled={
                    uninstalling ||
                    loadingUninstallPreview ||
                    Boolean(uninstallExecResult?.started)
                  }
                  onClick={() => void handleConfirmUninstall()}
                >
                  {uninstalling || uninstallExecResult?.started ? (
                    <>
                      <IconSync size={12} className="spin" />
                      <span>{tr.settings.uninstallRunningBtn}</span>
                    </>
                  ) : (
                    <span>{tr.settings.uninstallConfirmBtn}</span>
                  )}
                </button>
              </div>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
