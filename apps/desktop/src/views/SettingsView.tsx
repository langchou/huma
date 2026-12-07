import { useEffect, useRef, useState, type KeyboardEvent as ReactKeyboardEvent } from "react";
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
import "../styles/manage-spotify.css";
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
  onNavigateAgents?: () => void;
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
  onNavigateAgents,
  onCopyText,
  onNotify,
}: SettingsViewProps) {
  const [deviceName, setDeviceName] = useState(config?.deviceName ?? "");
  const [mirror, setMirror] = useState(config?.update?.mirror ?? "");
  const [proxy, setProxy] = useState(config?.update?.proxy ?? "");
  const [idleDelay, setIdleDelay] = useState(config?.idleSeconds ?? 45);
  const [pollInterval, setPollInterval] = useState(config?.intervalSeconds ?? 10);

  const idleDebounceRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const pollDebounceRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const lastSavedIdleRef = useRef(config?.idleSeconds ?? 45);
  const lastSavedPollRef = useRef(config?.intervalSeconds ?? 10);
  const isZh = /[\u4e00-\u9fff]/.test(tr.settings.title);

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
    const nextIdle = config?.idleSeconds ?? 45;
    const nextPoll = config?.intervalSeconds ?? 10;
    setIdleDelay(nextIdle);
    setPollInterval(nextPoll);
    lastSavedIdleRef.current = nextIdle;
    lastSavedPollRef.current = nextPoll;
  }, [config]);

  useEffect(() => {
    return () => {
      if (idleDebounceRef.current) clearTimeout(idleDebounceRef.current);
      if (pollDebounceRef.current) clearTimeout(pollDebounceRef.current);
    };
  }, []);

  const commitIdleDelay = (nextValue: number) => {
    if (idleDebounceRef.current) {
      clearTimeout(idleDebounceRef.current);
      idleDebounceRef.current = null;
    }
    if (nextValue !== lastSavedIdleRef.current) {
      lastSavedIdleRef.current = nextValue;
      void onUpdateConfig({ idleSeconds: nextValue });
    }
  };

  const scheduleIdleDelaySave = (nextValue: number) => {
    if (idleDebounceRef.current) clearTimeout(idleDebounceRef.current);
    idleDebounceRef.current = setTimeout(() => {
      idleDebounceRef.current = null;
      commitIdleDelay(nextValue);
    }, 320);
  };

  const commitPollInterval = (nextValue: number) => {
    if (pollDebounceRef.current) {
      clearTimeout(pollDebounceRef.current);
      pollDebounceRef.current = null;
    }
    if (nextValue !== lastSavedPollRef.current) {
      lastSavedPollRef.current = nextValue;
      void onUpdateConfig({ intervalSeconds: nextValue });
    }
  };

  const schedulePollIntervalSave = (nextValue: number) => {
    if (pollDebounceRef.current) clearTimeout(pollDebounceRef.current);
    pollDebounceRef.current = setTimeout(() => {
      pollDebounceRef.current = null;
      commitPollInterval(nextValue);
    }, 320);
  };

  const handleOpenMainAgents = () => {
    if (onNavigateAgents) {
      onNavigateAgents();
      return;
    }
    const navButtons = Array.from(
      document.querySelectorAll<HTMLButtonElement>(".sidebar-nav .nav-item"),
    );
    const target = navButtons.find((btn) =>
      (btn.textContent || "").trim().startsWith(tr.nav.agents),
    );
    target?.click();
  };

  const handleTabListKeyDown = (e: ReactKeyboardEvent<HTMLDivElement>) => {
    if (e.key !== "ArrowLeft" && e.key !== "ArrowRight" && e.key !== "Home" && e.key !== "End") {
      return;
    }
    const idx = tabs.findIndex(([id]) => id === tab);
    if (idx === -1) return;
    e.preventDefault();
    let nextIdx = idx;
    if (e.key === "ArrowRight") nextIdx = (idx + 1) % tabs.length;
    else if (e.key === "ArrowLeft") nextIdx = (idx - 1 + tabs.length) % tabs.length;
    else if (e.key === "Home") nextIdx = 0;
    else if (e.key === "End") nextIdx = tabs.length - 1;
    const nextTabId = tabs[nextIdx]?.[0];
    if (nextTabId) {
      onSelectTab(nextTabId);
      requestAnimationFrame(() => {
        document.getElementById(`settings-tab-${nextTabId}`)?.focus();
      });
    }
  };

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

  const closeToTrayEnabled = config?.closeToTray ?? bootstrap?.closeToTray ?? true;
  const autoCheckEnabled = config?.update?.autoCheck ?? true;
  const autoDownloadEnabled = config?.update?.autoDownload ?? false;

  return (
    <div className="page-scroll mg-view mg-view-settings">
      <div className="page-wrap">
        <div className="page-header">
          <h1 className="page-title">{tr.settings.title}</h1>
          <div
            className="segmented mg-settings-tabs chrome"
            role="tablist"
            aria-label={tr.settings.title}
            onKeyDown={handleTabListKeyDown}
          >
            {tabs.map(([id, label]) => (
              <button
                key={id}
                id={`settings-tab-${id}`}
                type="button"
                role="tab"
                aria-selected={tab === id}
                aria-controls={`settings-panel-${id}`}
                tabIndex={tab === id ? 0 : -1}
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
          <div
            role="tabpanel"
            id="settings-panel-general"
            aria-labelledby="settings-tab-general"
            className="mg-settings-panel"
          >
            <section className="mg-settings-section">
              <div className="mg-settings-section-bar">
                <h2 className="mg-settings-section-title">
                  {isZh ? "外观与偏好" : "Appearance & Preferences"}
                </h2>
              </div>
              <div className="list mg-editorial-group">
                <div className="list-row" style={{ flexWrap: "wrap" }}>
                  <div>
                    <div className="mg-row-title">{tr.settings.theme}</div>
                    <div className="mg-desc">{tr.settings.themeDesc}</div>
                  </div>
                  <div
                    className="segmented chrome"
                    role="radiogroup"
                    aria-label={tr.settings.theme}
                  >
                    <button
                      type="button"
                      role="radio"
                      aria-checked={theme === "system"}
                      className={`seg-btn ${theme === "system" ? "active" : ""}`}
                      onClick={() => onChangeTheme("system")}
                    >
                      {tr.top.themeSystem}
                    </button>
                    <button
                      type="button"
                      role="radio"
                      aria-checked={theme === "light"}
                      className={`seg-btn ${theme === "light" ? "active" : ""}`}
                      onClick={() => onChangeTheme("light")}
                    >
                      {tr.top.themeLight}
                    </button>
                    <button
                      type="button"
                      role="radio"
                      aria-checked={theme === "dark"}
                      className={`seg-btn ${theme === "dark" ? "active" : ""}`}
                      onClick={() => onChangeTheme("dark")}
                    >
                      {tr.top.themeDark}
                    </button>
                  </div>
                </div>

                <div className="list-row" style={{ flexWrap: "wrap" }}>
                  <div>
                    <div className="mg-row-title">{tr.settings.language}</div>
                    <div className="mg-desc">
                      {isZh
                        ? "修改后立即生效，并保存在本机偏好设置中"
                        : "Applies immediately and saves to your local preferences"}
                    </div>
                  </div>
                  <div
                    className="segmented chrome"
                    role="radiogroup"
                    aria-label={tr.settings.language}
                  >
                    <button
                      type="button"
                      role="radio"
                      aria-checked={languagePref === "zh-CN"}
                      className={`seg-btn ${languagePref === "zh-CN" ? "active" : ""}`}
                      onClick={() => void onChangeLanguage("zh-CN")}
                    >
                      简体中文
                    </button>
                    <button
                      type="button"
                      role="radio"
                      aria-checked={languagePref === "en"}
                      className={`seg-btn ${languagePref === "en" ? "active" : ""}`}
                      onClick={() => void onChangeLanguage("en")}
                    >
                      English
                    </button>
                    <button
                      type="button"
                      role="radio"
                      aria-checked={languagePref === "auto"}
                      className={`seg-btn ${languagePref === "auto" ? "active" : ""}`}
                      onClick={() => void onChangeLanguage("auto")}
                    >
                      {tr.settings.langAuto}
                    </button>
                  </div>
                </div>

                <div className="list-row" style={{ flexWrap: "wrap", gap: 14 }}>
                  <div style={{ flex: 1, minWidth: 220 }}>
                    <div className="mg-row-title">{tr.settings.resourceProfile}</div>
                    <div className="mg-desc">
                      {isZh
                        ? "平衡后台扫描与上传节奏，在安静省电与即时同步之间按需切换"
                        : "Balances background scanning and upload speed against battery life"}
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
                    <label htmlFor="settings-device-name" className="mg-row-label">
                      {tr.settings.deviceName}
                    </label>
                    <div id="settings-device-name-desc" className="mg-desc">
                      {isZh
                        ? "用于在跨设备会话列表中识别这台电脑"
                        : "Identifies this computer in your cross-device session history"}
                    </div>
                  </div>
                  <input
                    id="settings-device-name"
                    aria-describedby="settings-device-name-desc"
                    className="input"
                    style={{ width: 200 }}
                    value={deviceName}
                    onChange={(e) => setDeviceName(e.target.value)}
                    onBlur={saveGeneralIdentity}
                    onKeyDown={(e) => {
                      if (e.key === "Enter") saveGeneralIdentity();
                    }}
                  />
                </div>

                <div className="list-row">
                  <div>
                    <div style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: 8 }}>
                      <label
                        id="settings-launch-at-login-label"
                        htmlFor="settings-launch-at-login"
                        className="mg-row-label"
                      >
                        {tr.settings.launchAtLogin}
                      </label>
                      {autostart?.daemonLaunchAgentSupported &&
                        autostart.daemonLaunchAgentInstalled && (
                          <span className="pill pill-live">{tr.settings.launchAgentBadge}</span>
                        )}
                    </div>
                    <div id="settings-launch-at-login-desc" className="mg-desc">
                      {tr.settings.launchAtLoginDesc}
                    </div>
                  </div>
                  <button
                    id="settings-launch-at-login"
                    type="button"
                    role="switch"
                    aria-checked={Boolean(autostart?.appAutostartEnabled)}
                    aria-labelledby="settings-launch-at-login-label"
                    aria-describedby="settings-launch-at-login-desc"
                    className={`mac-switch chrome ${autostart?.appAutostartEnabled ? "on" : ""}`}
                    onClick={() => void onToggleAutostart(!autostart?.appAutostartEnabled)}
                  >
                    <span className="mac-switch-thumb" />
                  </button>
                </div>

                <div className="list-row">
                  <div>
                    <label
                      id="settings-close-to-tray-label"
                      htmlFor="settings-close-to-tray"
                      className="mg-row-label"
                    >
                      {tr.settings.closeToTray}
                    </label>
                    <div id="settings-close-to-tray-desc" className="mg-desc">
                      {tr.settings.closeToTrayDesc}
                    </div>
                  </div>
                  <button
                    id="settings-close-to-tray"
                    type="button"
                    role="switch"
                    aria-checked={closeToTrayEnabled}
                    aria-labelledby="settings-close-to-tray-label"
                    aria-describedby="settings-close-to-tray-desc"
                    className={`mac-switch chrome ${closeToTrayEnabled ? "on" : ""}`}
                    onClick={() => void onUpdateConfig({ closeToTray: !closeToTrayEnabled })}
                  >
                    <span className="mac-switch-thumb" />
                  </button>
                </div>
              </div>
            </section>

            {/* Data & Maintenance Editorial Section */}
            <section className="mg-settings-section">
              <div className="mg-settings-section-bar">
                <h2 className="mg-settings-section-title">
                  {isZh ? "数据与维护" : "Data & Maintenance"}
                </h2>
              </div>
              <div className="list mg-editorial-group">
                <div className="list-row mg-row-stacked">
                  <div
                    style={{
                      display: "flex",
                      flexWrap: "wrap",
                      alignItems: "center",
                      justifyContent: "space-between",
                      gap: 14,
                    }}
                  >
                    <div style={{ flex: 1, minWidth: 220 }}>
                      <div className="mg-row-title">{tr.migration.gitExportTitle}</div>
                      <div className="mg-desc">{tr.migration.gitExportDesc}</div>
                    </div>
                    <button
                      type="button"
                      className="btn btn-sm mg-btn-surface chrome"
                      data-kubai-trigger=""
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
                        <div className="mono selectable truncate" style={{ fontSize: 12 }}>
                          {shortenHomePath(gitExportResult.outDir)}
                        </div>
                        {gitExportResult.skippedUnhydrated > 0 && (
                          <div className="mg-desc" style={{ marginTop: 0 }}>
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

                {/* Lossless Local Snapshot Coalescing & Orphan Cache Cleanup */}
                <div className="list-row mg-row-stacked">
                  <div
                    style={{
                      display: "flex",
                      flexWrap: "wrap",
                      alignItems: "center",
                      justifyContent: "space-between",
                      gap: 14,
                    }}
                  >
                    <div style={{ flex: 1, minWidth: 220 }}>
                      <div className="mg-row-title">{tr.migration.localOptimizeTitle}</div>
                      <div className="mg-desc">
                        {isZh
                          ? "合并重复自动快照并回收孤儿分块，不删除任何对话轮次"
                          : "Coalesces duplicate auto-snapshots and reclaims orphan chunks without removing any conversation turns"}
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
                        className="btn btn-sm mg-btn-surface chrome"
                        data-kubai-trigger=""
                        disabled={localCoalesceBusy !== null}
                        onClick={() => void handleCompactLocalStorage(true)}
                      >
                        <IconSliders size={12} />
                        <span>
                          {localCoalesceBusy === "preview"
                            ? tr.migration.localOptimizePreviewingBtn
                            : isZh
                              ? "预览清理方案"
                              : "Preview Cleanup"}
                        </span>
                      </button>
                      {canConfirmLocalCoalesce && (
                        <button
                          type="button"
                          className="btn btn-sm btn-primary mg-btn-cta-sm chrome"
                          data-kubai-trigger=""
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
                                ? isZh
                                  ? "扫描完成（尚未修改本地数据）"
                                  : "Scan complete (no local files modified yet)"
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
                            <div className="mg-desc" style={{ marginTop: 0 }}>
                              {tr.migration.localOptimizeSafetyNote}
                            </div>
                          </>
                        )}
                      </div>
                    </div>
                  )}
                </div>

                <div className="list-row" style={{ flexWrap: "wrap", gap: 14 }}>
                  <div style={{ flex: 1, minWidth: 220 }}>
                    <div style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: 8 }}>
                      <span className="mg-row-title">{tr.migration.v1RowTitle}</span>
                      {migrationStatus?.migrated || bootstrap?.v2Migrated ? (
                        <span className="pill pill-live">{tr.migration.migratedBadge}</span>
                      ) : migrationStatus?.v1RepoExists || bootstrap?.v1RepoExists ? (
                        <span className="pill pill-amber">{tr.migration.pendingBadge}</span>
                      ) : null}
                    </div>
                    <div className="mg-desc">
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
                        migrationStatus?.migrated || bootstrap?.v2Migrated
                          ? "mg-btn-surface"
                          : "btn-primary mg-btn-cta-sm"
                      } chrome`}
                      onClick={onOpenMigrationWizard}
                    >
                      {tr.migration.openWizardBtn}
                    </button>
                  )}
                </div>

                <div className="list-row" style={{ flexWrap: "wrap", gap: 14 }}>
                  <div style={{ flex: 1, minWidth: 220 }}>
                    <div className="mg-row-title">{tr.settings.uninstallTitle}</div>
                    <div className="mg-desc">{tr.settings.uninstallDesc}</div>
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
            </section>
          </div>
        )}

        {/* Tab 2: Sync & Daemon */}
        {tab === "daemon" && (
          <div
            role="tabpanel"
            id="settings-panel-daemon"
            aria-labelledby="settings-tab-daemon"
            className="mg-settings-panel"
          >
            <section className="mg-settings-section">
              <div className="mg-settings-section-bar">
                <h2 className="mg-settings-section-title">
                  {isZh ? "自动同步与扫描" : "Auto-Sync & Polling"}
                </h2>
              </div>
              <div className="list mg-editorial-group">
                <div className="list-row">
                  <div>
                    <label
                      id="settings-auto-sync-label"
                      htmlFor="settings-auto-sync"
                      className="mg-row-label"
                    >
                      {tr.settings.autoSync}
                    </label>
                    <div id="settings-auto-sync-desc" className="mg-desc">
                      {isZh
                        ? "检测到新对话后先保存在本地，电脑空闲片刻即自动加密同步至云端"
                        : "Saves new conversations locally first, then encrypts and syncs to the cloud once idle"}
                    </div>
                  </div>
                  <button
                    id="settings-auto-sync"
                    type="button"
                    role="switch"
                    aria-checked={Boolean(config?.autoSync)}
                    aria-labelledby="settings-auto-sync-label"
                    aria-describedby="settings-auto-sync-desc"
                    className={`mac-switch chrome ${config?.autoSync ? "on" : ""}`}
                    onClick={() => void onUpdateConfig({ autoSync: !config?.autoSync })}
                  >
                    <span className="mac-switch-thumb" />
                  </button>
                </div>

                <div className="list-row" style={{ flexWrap: "wrap" }}>
                  <div>
                    <label htmlFor="settings-idle-delay" className="mg-row-label">
                      {tr.settings.idleDelay}
                    </label>
                    <div className="mg-desc">
                      {isZh
                        ? "停止操作后等待这段时间再自动上传，避免编辑过程中频繁同步"
                        : "Waits this long after your last activity before automatically uploading"}
                    </div>
                  </div>
                  <div className="mg-range-wrap">
                    <input
                      id="settings-idle-delay"
                      type="range"
                      className="mg-range"
                      min={15}
                      max={180}
                      step={15}
                      value={idleDelay}
                      aria-valuemin={15}
                      aria-valuemax={180}
                      aria-valuenow={idleDelay}
                      aria-valuetext={`${idleDelay}${tr.settings.seconds}`}
                      onChange={(e) => {
                        const nextVal = Number(e.target.value);
                        setIdleDelay(nextVal);
                        scheduleIdleDelaySave(nextVal);
                      }}
                      onMouseUp={(e) => commitIdleDelay(Number(e.currentTarget.value))}
                      onTouchEnd={(e) => commitIdleDelay(Number(e.currentTarget.value))}
                      onKeyUp={(e) => commitIdleDelay(Number(e.currentTarget.value))}
                      onBlur={(e) => commitIdleDelay(Number(e.currentTarget.value))}
                    />
                    <span className="mono tabular mg-range-val">
                      {idleDelay}
                      {tr.settings.seconds}
                    </span>
                  </div>
                </div>

                <div className="list-row" style={{ flexWrap: "wrap" }}>
                  <div>
                    <label htmlFor="settings-poll-interval" className="mg-row-label">
                      {tr.settings.pollInterval}
                    </label>
                    <div className="mg-desc">
                      {isZh
                        ? "后台每隔多久检查一次本地 AI 工具是否有新的对话更新"
                        : "How often Huma checks local AI coding tools for new conversation updates"}
                    </div>
                  </div>
                  <div className="mg-range-wrap">
                    <input
                      id="settings-poll-interval"
                      type="range"
                      className="mg-range"
                      min={5}
                      max={60}
                      step={5}
                      value={pollInterval}
                      aria-valuemin={5}
                      aria-valuemax={60}
                      aria-valuenow={pollInterval}
                      aria-valuetext={`${pollInterval}${tr.settings.seconds}`}
                      onChange={(e) => {
                        const nextVal = Number(e.target.value);
                        setPollInterval(nextVal);
                        schedulePollIntervalSave(nextVal);
                      }}
                      onMouseUp={(e) => commitPollInterval(Number(e.currentTarget.value))}
                      onTouchEnd={(e) => commitPollInterval(Number(e.currentTarget.value))}
                      onKeyUp={(e) => commitPollInterval(Number(e.currentTarget.value))}
                      onBlur={(e) => commitPollInterval(Number(e.currentTarget.value))}
                    />
                    <span className="mono tabular mg-range-val">
                      {pollInterval}
                      {tr.settings.seconds}
                    </span>
                  </div>
                </div>

                <div className="list-row" style={{ flexWrap: "wrap" }}>
                  <div className="mg-row-title">{tr.settings.humaHome}</div>
                  <div style={{ display: "flex", alignItems: "center", gap: 10 }}>
                    <span
                      className="mono selectable"
                      style={{ fontSize: 12.5, color: "var(--mg-muted)" }}
                    >
                      {displayHumaHome}
                    </span>
                    <button
                      type="button"
                      className="btn btn-sm mg-btn-surface chrome"
                      data-kubai-trigger=""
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
            </section>

            <section className="mg-settings-section">
              <div className="mg-settings-section-bar">
                <h2 className="mg-settings-section-title">{tr.settings.daemonLogTitle}</h2>
                <div style={{ display: "flex", alignItems: "center", gap: 12 }}>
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
            </section>
          </div>
        )}

        {/* Tab 3: Agents */}
        {tab === "agents" && (
          <div
            role="tabpanel"
            id="settings-panel-agents"
            aria-labelledby="settings-tab-agents"
            className="mg-settings-panel"
          >
            <div className="mg-settings-callout">
              <div style={{ flex: 1, minWidth: 220 }}>
                <div className="mg-row-title">
                  {isZh ? "高级接入路径与 Skill 配置" : "Advanced Agent Paths & Skill Setup"}
                </div>
                <div className="mg-desc">
                  {isZh
                    ? "此处用于查看扫描路径、快速开关接入及安装 Antigravity Skill；如需配置自动镜像、跨 Agent 同步或批量镜像，请前往主「Agent」视图。"
                    : "Manage scan paths, quick connection switches, and Antigravity Skill setup here. Open the main Agents view for auto-mirroring and batch mirror controls."}
                </div>
              </div>
              <div className="mg-header-actions">
                <button
                  type="button"
                  className="btn btn-sm btn-primary mg-btn-cta-sm chrome"
                  data-kubai-trigger=""
                  onClick={handleOpenMainAgents}
                >
                  <span>{isZh ? "前往主 Agent 视图" : "Open Agents View"}</span>
                  <IconChevronRight size={12} />
                </button>
                <button
                  type="button"
                  className="btn btn-sm mg-btn-card-quiet chrome"
                  onClick={() => void onRescanHarnesses()}
                >
                  {tr.settings.rescanAgents}
                </button>
              </div>
            </div>

            {detectedAgents.length === 0 ? (
              <div className="list mg-editorial-group">
                <div className="list-row" style={{ color: "var(--mg-muted)", fontSize: 13 }}>
                  {tr.settings.noDetectedAgents}
                </div>
              </div>
            ) : (
              <>
                {connectedAgents.length > 0 && (
                  <section className="mg-settings-section">
                    <div className="mg-settings-section-bar">
                      <h2 className="mg-settings-section-title tabular">
                        {tr.agents.connectedHeading} ({connectedAgents.length})
                      </h2>
                    </div>
                    <div className="list mg-editorial-group">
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
                            className="list-row"
                            title={pathTip}
                          >
                            <div className="agent-connect-main">
                              <AgentIcon harness={agent.harness} variant="badge" size={20} />
                              <div className="agent-connect-copy">
                                <div className="mg-row-title truncate">{name}</div>
                                <div className="mg-desc tabular" style={{ marginTop: 1 }}>
                                  {tr.agents.connectedStatus(count)}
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
                  </section>
                )}

                {disconnectedAgents.length > 0 && (
                  <section className="mg-settings-section">
                    <div className="mg-settings-section-bar">
                      <h2 className="mg-settings-section-title tabular">
                        {tr.agents.disconnectedHeading} ({disconnectedAgents.length})
                      </h2>
                    </div>
                    <div className="list mg-editorial-group">
                      {disconnectedAgents.map((agent) => {
                        const vis = getHarnessMeta(agent.harness);
                        const name = agent.displayName || vis.displayName;
                        const pathTip = agent.dataDir
                          ? shortenHomePath(agent.dataDir, bootstrap?.humaHome)
                          : undefined;
                        return (
                          <div
                            key={agent.harness}
                            className="list-row"
                            title={pathTip}
                          >
                            <div className="agent-connect-main">
                              <AgentIcon harness={agent.harness} variant="badge" size={20} />
                              <div className="agent-connect-copy">
                                <div className="mg-row-title truncate">{name}</div>
                                <div className="mg-desc" style={{ marginTop: 1 }}>
                                  {tr.agents.disconnectedStatus}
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
                  </section>
                )}
              </>
            )}

            {otherSupportedAgents.length > 0 && (
              <section className="mg-settings-section">
                <div className="list mg-editorial-group">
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
                            <span className="truncate" style={{ fontWeight: 500, color: "var(--mg-fg-2)" }}>
                              {agent.displayName || vis.displayName}
                            </span>
                          </div>
                          <span className="pill">{tr.overview.notDetected}</span>
                        </div>
                      );
                    })}
                </div>
              </section>
            )}

            <section className="mg-settings-section">
              <div className="mg-settings-section-bar">
                <h2 className="mg-settings-section-title">
                  {isZh ? "扩展集成" : "Extensions"}
                </h2>
              </div>
              <div className="list mg-editorial-group">
                <div className="list-row" style={{ flexWrap: "wrap" }}>
                  <div>
                    <div className="mg-row-title">{tr.settings.agySkill}</div>
                    <div className="mg-desc">{tr.settings.agySkillDesc}</div>
                  </div>
                  <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
                    <button
                      type="button"
                      className="btn btn-sm mg-btn-surface chrome"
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
            </section>
          </div>
        )}

        {/* Tab 4: Permissions & Privacy */}
        {tab === "permissions" && (
          <div
            role="tabpanel"
            id="settings-panel-permissions"
            aria-labelledby="settings-tab-permissions"
            className="mg-settings-panel"
          >
            <section className="mg-settings-section">
              <div className="mg-settings-section-bar">
                <h2 className="mg-settings-section-title">
                  {isZh ? "系统权限" : "System Permissions"}
                </h2>
              </div>
              <div className="list mg-editorial-group">
                {isMac && (
                  <div className="list-row mg-row-top" style={{ flexWrap: "wrap" }}>
                    <div style={{ flex: 1, minWidth: 240 }}>
                      <div style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: 8 }}>
                        <span className="mg-row-title">{tr.permissions.settingsFdaTitle}</span>
                        <span className={`pill ${fdaGranted ? "pill-live" : ""}`}>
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
                      <div className="mg-desc">{tr.permissions.settingsFdaDesc}</div>
                    </div>
                    <div style={{ display: "flex", alignItems: "center", gap: 8, flexShrink: 0 }}>
                      <button
                        type="button"
                        className="btn btn-sm mg-btn-surface chrome"
                        data-kubai-trigger=""
                        onClick={() => void onRefreshPermissions()}
                        disabled={checkingPermissions}
                      >
                        <IconSync size={11} className={checkingPermissions ? "spin" : undefined} />
                        <span>{tr.permissions.recheck}</span>
                      </button>
                      <button
                        type="button"
                        className={`btn btn-sm ${fdaGranted ? "mg-btn-surface" : "btn-primary mg-btn-cta-sm"} chrome`}
                        data-kubai-trigger=""
                        onClick={() => void onOpenPermissionSettings("fullDiskAccess")}
                      >
                        <IconExternalLink size={11} />
                        <span>{tr.permissions.openSystemSettings}</span>
                      </button>
                    </div>
                  </div>
                )}

                <div className="list-row" style={{ flexWrap: "wrap" }}>
                  <div style={{ flex: 1, minWidth: 220 }}>
                    <div style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: 8 }}>
                      <label
                        id="settings-login-items-label"
                        htmlFor="settings-login-items-switch"
                        className="mg-row-label"
                      >
                        {tr.permissions.loginItemsTitle}
                      </label>
                      {autostart?.daemonLaunchAgentSupported && autostart.daemonLaunchAgentInstalled && (
                        <span className="pill pill-live">{tr.settings.launchAgentBadge}</span>
                      )}
                    </div>
                    <div id="settings-login-items-desc" className="mg-desc">
                      {tr.permissions.loginItemsDesc}
                    </div>
                  </div>
                  <div style={{ display: "flex", alignItems: "center", gap: 10 }}>
                    {isMac && (
                      <button
                        type="button"
                        className="btn btn-sm mg-btn-surface chrome"
                        data-kubai-trigger=""
                        onClick={() => void onOpenPermissionSettings("loginItems")}
                      >
                        <IconExternalLink size={11} />
                        <span>{tr.permissions.openLoginItems}</span>
                      </button>
                    )}
                    <button
                      id="settings-login-items-switch"
                      type="button"
                      role="switch"
                      aria-checked={Boolean(autostart?.appAutostartEnabled)}
                      aria-labelledby="settings-login-items-label"
                      aria-describedby="settings-login-items-desc"
                      className={`mac-switch chrome ${autostart?.appAutostartEnabled ? "on" : ""}`}
                      onClick={() => void onToggleAutostart(!autostart?.appAutostartEnabled)}
                    >
                      <span className="mac-switch-thumb" />
                    </button>
                  </div>
                </div>
              </div>
            </section>

            {/* Local Directory Readability Audit */}
            <section className="mg-settings-section">
              <div className="mg-settings-section-bar">
                <h2 className="mg-settings-section-title">{tr.permissions.auditHeading}</h2>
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

              <div className="list mg-editorial-group">
                {!permissions ? (
                  <div className="list-row" style={{ color: "var(--mg-muted)", fontSize: 12.5 }}>
                    {tr.permissions.auditChecking}
                  </div>
                ) : activeAuditDirs.length === 0 && notFoundAuditDirs.length === 0 ? (
                  <div className="list-row" style={{ color: "var(--mg-muted)", fontSize: 12.5 }}>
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
                                color: "var(--mg-fg-2)",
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
                              <div className="mg-row-title">{entry.label}</div>
                              <div
                                className="mono selectable truncate"
                                style={{ fontSize: 12, color: "var(--mg-muted)" }}
                              >
                                {shortPath}
                              </div>
                            </div>
                          </div>
                          <span
                            className={`pill ${
                              entry.status === "readable"
                                ? "pill-live"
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
            </section>

            {/* Least-Privilege & Onboarding Reset */}
            <section className="mg-settings-section">
              <div className="mg-settings-section-bar">
                <h2 className="mg-settings-section-title">
                  {isZh ? "隐私保障与引导" : "Privacy & Onboarding"}
                </h2>
              </div>
              <div className="list mg-editorial-group">
                <div className="list-row mg-row-top" style={{ flexWrap: "wrap" }}>
                  <div style={{ display: "flex", alignItems: "flex-start", gap: 10, flex: 1, minWidth: 240 }}>
                    <span style={{ color: "var(--mg-live-text)", display: "inline-flex", marginTop: 2 }}>
                      <IconShieldCheck size={16} />
                    </span>
                    <div style={{ minWidth: 0 }}>
                      <div style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: 8 }}>
                        <span className="mg-row-title">{tr.permissions.guaranteeTitle}</span>
                        {(permissions?.requestedAuxiliaryPermissions.length ?? 0) === 0 && (
                          <span className="pill pill-live tabular">{tr.permissions.zeroAuxBadge}</span>
                        )}
                      </div>
                      <div className="mg-desc">{tr.permissions.guaranteeDesc}</div>
                    </div>
                  </div>
                  {isMac && (
                    <button
                      type="button"
                      className="btn btn-sm mg-btn-surface chrome"
                      data-kubai-trigger=""
                      onClick={() => void onOpenPermissionSettings("privacySecurity")}
                    >
                      <IconExternalLink size={11} />
                      <span>{tr.permissions.openPrivacySecurity}</span>
                    </button>
                  )}
                </div>

                <div className="list-row" style={{ flexWrap: "wrap" }}>
                  <div>
                    <div className="mg-row-title">{tr.permissions.reopenOnboardingTitle}</div>
                    <div className="mg-desc">{tr.permissions.reopenOnboardingDesc}</div>
                  </div>
                  <button
                    type="button"
                    className="btn btn-sm mg-btn-surface chrome"
                    onClick={() => void onReopenOnboarding()}
                  >
                    {tr.permissions.reopenOnboardingBtn}
                  </button>
                </div>
              </div>
            </section>
          </div>
        )}

        {/* Tab 5: Updates & About */}
        {tab === "updates" && (
          <div
            role="tabpanel"
            id="settings-panel-updates"
            aria-labelledby="settings-tab-updates"
            className="mg-settings-panel"
          >
            <section className="mg-settings-section">
              <div className="mg-settings-section-bar">
                <h2 className="mg-settings-section-title">
                  {isZh ? "版本与自动更新" : "Version & Updates"}
                </h2>
              </div>
              <div className="list mg-editorial-group">
                <div className="list-row" style={{ flexWrap: "wrap" }}>
                  <div style={{ display: "flex", alignItems: "center", gap: 12 }}>
                    <span className="huma-inline-mark huma-inline-mark-lg" aria-hidden="true">
                      <HumaBirdMark size={24} />
                    </span>
                    <div>
                      <div style={{ fontSize: 15, fontWeight: 600, color: "var(--mg-fg)" }}>
                        Huma Desktop{" "}
                        <span
                          className="mono tabular"
                          style={{ fontSize: 12.5, fontWeight: 450, color: "var(--mg-muted)" }}
                        >
                          v{currentVersion}
                        </span>
                      </div>
                      <div className="tabular" style={{ fontSize: 12.5, color: "var(--mg-muted)", marginTop: 2 }}>
                        {updatePhase === "checking" ? (
                          tr.settings.checking
                        ) : updatePhase === "readyToRestart" && updateState?.latestVersion ? (
                          <span style={{ color: "var(--mg-live-text)" }}>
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
                          <span style={{ color: "var(--mg-live-text)", fontWeight: 600 }}>
                            {tr.settings.updateAvailInline(
                              updateState.latestVersion,
                              updateState.assetSizeBytes
                                ? formatBytes(updateState.assetSizeBytes)
                                : "",
                            )}
                          </span>
                        ) : updatePhase === "error" && updateState?.error ? (
                          <span style={{ color: "var(--mg-red)" }}>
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
                        className="btn btn-sm btn-primary mg-btn-cta-sm chrome"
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
                      className="btn btn-sm mg-btn-surface chrome"
                      onClick={() => void onCheckUpdates()}
                      disabled={updatePhase === "checking"}
                    >
                      {updatePhase === "checking" ? tr.settings.checking : tr.settings.checkUpdate}
                    </button>
                  </div>
                </div>

                <div className="list-row" style={{ flexWrap: "wrap" }}>
                  <div>
                    <label
                      id="settings-auto-check-label"
                      htmlFor="settings-auto-check"
                      className="mg-row-label"
                    >
                      {tr.settings.autoCheck}
                    </label>
                    <div className="mg-desc">
                      {isZh
                        ? "定期在后台检查新版本并在有更新时通知你"
                        : "Periodically checks for new releases and lets you know when one is ready"}
                    </div>
                  </div>
                  <div style={{ display: "flex", alignItems: "center", gap: 10 }}>
                    <select
                      id="settings-update-interval"
                      aria-label={tr.settings.checkInterval}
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
                    <button
                      id="settings-auto-check"
                      type="button"
                      role="switch"
                      aria-checked={autoCheckEnabled}
                      aria-labelledby="settings-auto-check-label"
                      className={`mac-switch chrome ${autoCheckEnabled ? "on" : ""}`}
                      onClick={() =>
                        void onUpdateConfig({
                          update: {
                            ...(config?.update ?? {}),
                            autoCheck: !autoCheckEnabled,
                          },
                        })
                      }
                    >
                      <span className="mac-switch-thumb" />
                    </button>
                  </div>
                </div>

                <div className="list-row">
                  <div>
                    <label
                      id="settings-auto-download-label"
                      htmlFor="settings-auto-download"
                      className="mg-row-label"
                    >
                      {tr.settings.autoDownload}
                    </label>
                    <div id="settings-auto-download-desc" className="mg-desc">
                      {tr.settings.autoDownloadDesc}
                    </div>
                  </div>
                  <button
                    id="settings-auto-download"
                    type="button"
                    role="switch"
                    aria-checked={autoDownloadEnabled}
                    aria-labelledby="settings-auto-download-label"
                    aria-describedby="settings-auto-download-desc"
                    className={`mac-switch chrome ${autoDownloadEnabled ? "on" : ""}`}
                    onClick={() =>
                      void onUpdateConfig({
                        update: {
                          ...(config?.update ?? {}),
                          autoDownload: !autoDownloadEnabled,
                        },
                      })
                    }
                  >
                    <span className="mac-switch-thumb" />
                  </button>
                </div>
              </div>
            </section>

            <section className="mg-settings-section">
              <div className="mg-settings-section-bar">
                <h2 className="mg-settings-section-title">
                  {isZh ? "网络与校验" : "Network & Verification"}
                </h2>
              </div>
              <div className="list mg-editorial-group">
                <div className="list-row mg-row-stacked">
                  <div>
                    <label htmlFor="settings-update-mirror" className="mg-row-label">
                      {tr.settings.mirrorLabel}
                    </label>
                    <div id="settings-update-mirror-desc" className="mg-desc">
                      {tr.settings.mirrorDesc}
                    </div>
                  </div>
                  <input
                    id="settings-update-mirror"
                    aria-describedby="settings-update-mirror-desc"
                    className="input mono"
                    value={mirror}
                    onChange={(e) => setMirror(e.target.value)}
                    onBlur={saveUpdateNetwork}
                    placeholder="https://gh-proxy.example.com/"
                  />
                </div>

                <div className="list-row mg-row-stacked">
                  <div>
                    <label htmlFor="settings-update-proxy" className="mg-row-label">
                      {tr.settings.proxyLabel}
                    </label>
                    <div id="settings-update-proxy-desc" className="mg-desc">
                      {tr.settings.proxyDesc}
                    </div>
                  </div>
                  <input
                    id="settings-update-proxy"
                    aria-describedby="settings-update-proxy-desc"
                    className="input mono"
                    value={proxy}
                    onChange={(e) => setProxy(e.target.value)}
                    onBlur={saveUpdateNetwork}
                    placeholder="http://127.0.0.1:7890"
                  />
                </div>

                <div className="list-row" style={{ flexWrap: "wrap", fontSize: 12.5, color: "var(--mg-muted)" }}>
                  <div style={{ display: "flex", alignItems: "center", gap: 8, flex: 1, minWidth: 220 }}>
                    <span style={{ color: "var(--mg-live-text)", display: "inline-flex" }}>
                      <IconLock size={14} />
                    </span>
                    <span>
                      {isZh
                        ? "所有更新包均经过官方签名与校验和验证，安装失败时会自动回滚至原版本"
                        : "Every update is verified with signed checksums and rolls back automatically if installation fails"}
                    </span>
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
            </section>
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
                <div className="onboard-row uninstall-opt-row">
                  <div className="uninstall-opt-copy">
                    <div style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: 7 }}>
                      <label
                        id="settings-uninstall-purge-label"
                        htmlFor="settings-uninstall-purge-switch"
                        className="onboard-row-title"
                        style={{ cursor: "pointer" }}
                      >
                        {tr.settings.uninstallPurgeDataLabel}
                      </label>
                      {uninstallPreview && uninstallPreview.dataSizeBytes > 0 && (
                        <span className="pill tabular">
                          {formatBytes(uninstallPreview.dataSizeBytes)}
                        </span>
                      )}
                    </div>
                    <div id="settings-uninstall-purge-desc" className="onboard-row-sub">
                      {tr.settings.uninstallPurgeDataSafeHint}
                    </div>
                  </div>
                  <button
                    id="settings-uninstall-purge-switch"
                    type="button"
                    role="switch"
                    aria-checked={uninstallPurgeData}
                    aria-labelledby="settings-uninstall-purge-label"
                    aria-describedby="settings-uninstall-purge-desc"
                    disabled={uninstalling || Boolean(uninstallExecResult?.started)}
                    className={`mac-switch chrome ${uninstallPurgeData ? "on" : ""}`}
                    onClick={() => setUninstallPurgeData((v) => !v)}
                  >
                    <span className="mac-switch-thumb" />
                  </button>
                </div>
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
              <span style={{ fontSize: 12.5, color: "var(--mg-muted)" }}>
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
