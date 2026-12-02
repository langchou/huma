import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Sidebar } from "./components/Sidebar.tsx";
import { TitleBar } from "./components/TitleBar.tsx";
import { Toast, type ToastMessage } from "./components/Toast.tsx";
import { UpdateModal } from "./components/UpdateModal.tsx";
import { getTranslations } from "./lib/i18n.ts";
import { formatIpcError, humaApi, subscribeEvent } from "./lib/ipc.ts";
import type {
  AppBootstrap,
  AutostartStatus,
  ConfigPatch,
  ConfiguredRemote,
  DaemonStatusReport,
  DesktopUpdateState,
  DetectedHarnessInfo,
  GitLogEntry,
  GitRefsResult,
  HarnessType,
  HumaConfig,
  LanguagePreference,
  ListSessionsResult,
  Locale,
  NavView,
  SettingsTab,
  StatusReport,
  ThemePreference,
  ToolAvailability,
} from "./lib/types.ts";
import { HistoryView } from "./views/HistoryView.tsx";
import { OverviewView } from "./views/OverviewView.tsx";
import { RemotesView } from "./views/RemotesView.tsx";
import {
  buildUnifiedSessions,
  SessionsView,
  type UnifiedSessionRow,
} from "./views/SessionsView.tsx";
import { SettingsView } from "./views/SettingsView.tsx";

const THEME_STORAGE_KEY = "huma.desktop.theme";

function readStoredTheme(): ThemePreference {
  try {
    const raw = window.localStorage.getItem(THEME_STORAGE_KEY);
    if (raw === "light" || raw === "dark" || raw === "system") return raw;
  } catch {
    // ignore storage errors
  }
  return "system";
}

export function App() {
  const [nav, setNav] = useState<NavView>("overview");
  const [settingsTab, setSettingsTab] = useState<SettingsTab>("general");
  const [sidebarCollapsed, setSidebarCollapsed] = useState(false);
  const [theme, setTheme] = useState<ThemePreference>(readStoredTheme);

  const [bootstrap, setBootstrap] = useState<AppBootstrap | null>(null);
  const [locale, setLocale] = useState<Locale>("zh-CN");
  const [languagePref, setLanguagePref] = useState<LanguagePreference>("auto");

  const [config, setConfig] = useState<HumaConfig | null>(null);
  const [status, setStatus] = useState<StatusReport | null>(null);
  const [harnesses, setHarnesses] = useState<DetectedHarnessInfo[]>([]);
  const [daemon, setDaemon] = useState<DaemonStatusReport | null>(null);
  const [autostart, setAutostart] = useState<AutostartStatus | null>(null);
  const [sessionsData, setSessionsData] = useState<ListSessionsResult | null>(null);
  const [gitRefs, setGitRefs] = useState<GitRefsResult | null>(null);
  const [commits, setCommits] = useState<GitLogEntry[]>([]);
  const [hasMoreCommits, setHasMoreCommits] = useState(false);
  const [remotes, setRemotes] = useState<ConfiguredRemote[]>([]);
  const [tools, setTools] = useState<ToolAvailability | null>(null);
  const [updateState, setUpdateState] = useState<DesktopUpdateState | null>(null);

  // Cross-view selection state
  const [selectedAgent, setSelectedAgent] = useState<HarnessType | "all">("all");
  const [selectedSessionKey, setSelectedSessionKey] = useState<string | null>(null);
  const [selectedCommitSha, setSelectedCommitSha] = useState<string | null>(null);
  const [updateModalOpen, setUpdateModalOpen] = useState(false);
  const [refreshToken, setRefreshToken] = useState(0);

  // Busy flags
  const [initializing, setInitializing] = useState(false);
  const [syncing, setSyncing] = useState(false);
  const [snapshotting, setSnapshotting] = useState(false);
  const [daemonOp, setDaemonOp] = useState(false);
  const [gitBusyOp, setGitBusyOp] = useState<string | null>(null);

  // Toast feedback
  const [toast, setToast] = useState<ToastMessage | null>(null);
  const toastTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  const tr = useMemo(() => getTranslations(locale), [locale]);

  const notify = useCallback((text: string, tone: "info" | "success" | "error" = "info") => {
    setToast({ id: Date.now(), text, tone });
    if (toastTimerRef.current) clearTimeout(toastTimerRef.current);
    toastTimerRef.current = setTimeout(() => setToast(null), 3200);
  }, []);

  // Apply theme attribute to document root
  useEffect(() => {
    document.documentElement.dataset.theme = theme;
    try {
      window.localStorage.setItem(THEME_STORAGE_KEY, theme);
    } catch {
      // ignore
    }
  }, [theme]);

  useEffect(() => {
    document.documentElement.lang = locale;
  }, [locale]);

  const refreshGitAndSessions = useCallback(async () => {
    const [st, sess, refs, log] = await Promise.allSettled([
      humaApi.getStatus({ includeLive: true }),
      humaApi.listSessions({ includeLive: true }),
      humaApi.gitListRefs(),
      humaApi.gitLog({ limit: 60, all: true }),
    ]);
    if (st.status === "fulfilled") setStatus(st.value);
    if (sess.status === "fulfilled") setSessionsData(sess.value);
    if (refs.status === "fulfilled") setGitRefs(refs.value);
    if (log.status === "fulfilled") {
      setCommits(log.value.entries);
      setHasMoreCommits(log.value.hasMore);
    }
    setRefreshToken((n) => n + 1);
  }, []);

  const refreshRemotes = useCallback(async () => {
    const res = await humaApi.listRemotes();
    setRemotes(res.remotes);
  }, []);

  const loadAll = useCallback(async () => {
    try {
      const boot = await humaApi.getAppBootstrap();
      setBootstrap(boot);
      setLocale(boot.locale);
      setLanguagePref(boot.savedLanguage ?? "auto");

      const [
        cfgRes,
        harRes,
        daeRes,
        autoRes,
        remRes,
        toolRes,
        updRes,
      ] = await Promise.allSettled([
        humaApi.getConfig(),
        humaApi.detectHarnesses(),
        humaApi.getDaemonStatus(),
        humaApi.getAutostartStatus(),
        humaApi.listRemotes(),
        humaApi.checkToolAvailability(),
        humaApi.updateGetState(),
      ]);

      if (cfgRes.status === "fulfilled") setConfig(cfgRes.value);
      if (harRes.status === "fulfilled") setHarnesses(harRes.value.harnesses);
      if (daeRes.status === "fulfilled") setDaemon(daeRes.value);
      if (autoRes.status === "fulfilled") setAutostart(autoRes.value);
      if (remRes.status === "fulfilled") setRemotes(remRes.value.remotes);
      if (toolRes.status === "fulfilled") setTools(toolRes.value);
      if (updRes.status === "fulfilled") setUpdateState(updRes.value);

      if (boot.initialized) {
        await refreshGitAndSessions();
      }
    } catch (err) {
      notify(formatIpcError(err), "error");
    }
  }, [notify, refreshGitAndSessions]);

  useEffect(() => {
    void loadAll();
  }, [loadAll]);

  // Subscribe to Tauri v2 push events
  useEffect(() => {
    let active = true;
    const unlisteners: Array<() => void> = [];

    const setup = async () => {
      const subs = await Promise.all([
        subscribeEvent("daemon:state-changed", (payload) => {
          if (active) setDaemon(payload);
        }),
        subscribeEvent("update:state-changed", (payload) => {
          if (active) setUpdateState(payload);
        }),
        subscribeEvent("git:operation-status", (payload) => {
          if (!active) return;
          setGitBusyOp(payload.running ? payload.op : null);
          if (payload.op === "sync") setSyncing(payload.running);
        }),
        subscribeEvent("nav:navigate", (payload) => {
          if (!active) return;
          if (payload.view) setNav(payload.view);
          if (
            payload.tab === "general" ||
            payload.tab === "daemon" ||
            payload.tab === "agents" ||
            payload.tab === "updates"
          ) {
            setSettingsTab(payload.tab);
          }
          if (payload.openUpdateModal) {
            setUpdateModalOpen(true);
          }
        }),
      ]);
      if (!active) {
        for (const u of subs) u();
      } else {
        unlisteners.push(...subs);
      }
    };

    void setup();
    return () => {
      active = false;
      for (const u of unlisteners) u();
    };
  }, []);

  // Derived session counts per agent
  const unifiedSessions = useMemo(
    () => buildUnifiedSessions(sessionsData),
    [sessionsData],
  );
  const sessionCountsByHarness = useMemo(() => {
    const map: Record<string, number> = {};
    for (const s of unifiedSessions) {
      map[s.harness] = (map[s.harness] ?? 0) + 1;
    }
    return map;
  }, [unifiedSessions]);

  // Actions
  const handleCopyText = useCallback(
    (text: string) => {
      if (navigator.clipboard?.writeText) {
        navigator.clipboard.writeText(text).catch(() => {});
      }
      notify(`${tr.toasts.copied}: ${text.slice(0, 44)}`, "info");
    },
    [notify, tr],
  );

  const handleInitHuma = async () => {
    setInitializing(true);
    try {
      await humaApi.initHuma();
      await loadAll();
      notify(tr.toasts.initialized, "success");
    } catch (err) {
      notify(formatIpcError(err), "error");
    } finally {
      setInitializing(false);
    }
  };

  const handleSyncNow = async (remoteName?: string) => {
    setSyncing(true);
    setGitBusyOp("sync");
    try {
      if (remoteName) {
        await humaApi.gitSync({ remoteName });
      } else {
        await humaApi.daemonSyncNow();
      }
      await refreshGitAndSessions();
      await refreshRemotes();
      notify(tr.toasts.syncDone, "success");
    } catch (err) {
      notify(formatIpcError(err), "error");
    } finally {
      setSyncing(false);
      setGitBusyOp(null);
    }
  };

  const handleSnapshotAll = async () => {
    setSnapshotting(true);
    setGitBusyOp("snapshot");
    try {
      const res = await humaApi.snapshotNow({ all: true });
      await refreshGitAndSessions();
      if (res.committed && res.shortSha) {
        setSelectedCommitSha(res.sha);
        notify(tr.toasts.snapshotDone(res.shortSha), "success");
      } else {
        notify(res.reason || tr.toasts.snapshotNoChanges, "info");
      }
    } catch (err) {
      notify(formatIpcError(err), "error");
    } finally {
      setSnapshotting(false);
      setGitBusyOp(null);
    }
  };

  const handleSnapshotSession = async (row: UnifiedSessionRow) => {
    try {
      const res = await humaApi.snapshotNow({
        all: row.isUntrackedLive,
        projectFingerprint: row.projectFingerprint,
        sessionSlug: row.isUntrackedLive ? undefined : row.slug,
        harness: row.harness,
      });
      await refreshGitAndSessions();
      if (res.committed && res.shortSha) {
        notify(tr.toasts.snapshotDone(res.shortSha), "success");
      } else {
        notify(res.reason || tr.toasts.snapshotNoChanges, "info");
      }
    } catch (err) {
      notify(formatIpcError(err), "error");
    }
  };

  const handleTogglePauseDaemon = async () => {
    setDaemonOp(true);
    try {
      const paused = Boolean(daemon?.state?.paused || daemon?.state?.phase === "paused");
      if (paused) {
        await humaApi.daemonResume();
      } else {
        await humaApi.daemonPause();
      }
      const next = await humaApi.getDaemonStatus();
      setDaemon(next);
    } catch (err) {
      notify(formatIpcError(err), "error");
    } finally {
      setDaemonOp(false);
    }
  };

  const handleToggleRunDaemon = async () => {
    setDaemonOp(true);
    try {
      if (daemon?.running) {
        await humaApi.daemonStop();
      } else {
        await humaApi.daemonStart({
          idleSeconds: config?.idleSeconds,
          intervalSeconds: config?.intervalSeconds,
        });
      }
      const next = await humaApi.getDaemonStatus();
      setDaemon(next);
    } catch (err) {
      notify(formatIpcError(err), "error");
    } finally {
      setDaemonOp(false);
    }
  };

  const handlePull = async () => {
    setGitBusyOp("pull");
    try {
      await humaApi.gitPull({ autoMerge: true });
      await refreshGitAndSessions();
      notify(tr.toasts.pulled, "success");
    } catch (err) {
      notify(formatIpcError(err), "error");
    } finally {
      setGitBusyOp(null);
    }
  };

  const handlePush = async () => {
    setGitBusyOp("push");
    try {
      await humaApi.gitPush({ autoForkOnDiverge: true });
      await refreshGitAndSessions();
      notify(tr.toasts.pushed, "success");
    } catch (err) {
      notify(formatIpcError(err), "error");
    } finally {
      setGitBusyOp(null);
    }
  };

  const handleCreateCheckpoint = async (name?: string, message?: string) => {
    setGitBusyOp("checkpoint");
    try {
      const res = await humaApi.gitCreateCheckpoint({ name, message });
      await refreshGitAndSessions();
      notify(tr.toasts.checkpointCreated(res.tagName || res.name || "HEAD"), "success");
    } catch (err) {
      notify(formatIpcError(err), "error");
    } finally {
      setGitBusyOp(null);
    }
  };

  const handleSwitchBranch = async (name: string) => {
    setGitBusyOp("checkout");
    try {
      await humaApi.gitSwitchBranch(name);
      await refreshGitAndSessions();
      notify(tr.toasts.switchedBranch(name), "success");
    } catch (err) {
      notify(formatIpcError(err), "error");
    } finally {
      setGitBusyOp(null);
    }
  };

  const handleMergeRef = async (refName: string) => {
    setGitBusyOp("merge");
    try {
      const res = await humaApi.gitMerge({ refName });
      await refreshGitAndSessions();
      if (res.mergeCommit) setSelectedCommitSha(res.mergeCommit);
      notify(tr.toasts.merged(refName), "success");
    } catch (err) {
      notify(formatIpcError(err), "error");
    } finally {
      setGitBusyOp(null);
    }
  };

  const handleLoadMoreCommits = async () => {
    try {
      const res = await humaApi.gitLog({ limit: 60, skip: commits.length, all: true });
      setCommits((prev) => [...prev, ...res.entries]);
      setHasMoreCommits(res.hasMore);
    } catch (err) {
      notify(formatIpcError(err), "error");
    }
  };

  const handleChangeLanguage = async (pref: LanguagePreference) => {
    try {
      const res = await humaApi.setLanguage(pref);
      setLocale(res.locale);
      setLanguagePref(res.savedLanguage ?? "auto");
      setBootstrap((prev) =>
        prev ? { ...prev, locale: res.locale, savedLanguage: res.savedLanguage } : prev,
      );
      notify(getTranslations(res.locale).toasts.configSaved, "success");
    } catch (err) {
      notify(formatIpcError(err), "error");
    }
  };

  const handleToggleLanguageQuick = () => {
    void handleChangeLanguage(locale === "zh-CN" ? "en" : "zh-CN");
  };

  const handleCycleTheme = () => {
    setTheme((cur) => (cur === "system" ? "light" : cur === "light" ? "dark" : "system"));
  };

  const handleUpdateConfig = async (patch: ConfigPatch) => {
    try {
      const next = await humaApi.updateConfig(patch);
      setConfig((prev) => (prev ? { ...prev, ...next } : next));
      if (patch.closeToTray !== undefined) {
        setBootstrap((prev) =>
          prev ? { ...prev, closeToTray: patch.closeToTray } : prev,
        );
      }
      notify(tr.toasts.configSaved, "success");
    } catch (err) {
      notify(formatIpcError(err), "error");
    }
  };

  const handleToggleAutostart = async (enabled: boolean) => {
    try {
      const res = await humaApi.setAppAutostart(enabled);
      setAutostart((prev) =>
        prev
          ? { ...prev, appAutostartEnabled: res.enabled }
          : {
              appAutostartEnabled: res.enabled,
              daemonLaunchAgentSupported: false,
              daemonLaunchAgentInstalled: false,
              daemonLaunchAgentLoaded: null,
            },
      );
      notify(tr.toasts.configSaved, "success");
    } catch (err) {
      notify(formatIpcError(err), "error");
    }
  };

  const handleInstallCli = async () => {
    try {
      const res = await humaApi.installBundledCli();
      setBootstrap((prev) =>
        prev ? { ...prev, cliVersion: res.cliVersion ?? prev.appVersion } : prev,
      );
      const label = res.cliVersion
        ? `${res.targetPath} (v${res.cliVersion})`
        : res.targetPath;
      notify(label, "success");
    } catch (err) {
      notify(formatIpcError(err), "error");
    }
  };

  const handleToggleHarness = async (harness: HarnessType, enabled: boolean) => {
    try {
      const next = await humaApi.setHarnessEnabled(harness, enabled);
      setConfig(next);
      setHarnesses((prev) =>
        prev.map((h) => (h.harness === harness ? { ...h, enabled } : h)),
      );
    } catch (err) {
      notify(formatIpcError(err), "error");
    }
  };

  const handleRescanHarnesses = async () => {
    try {
      const res = await humaApi.detectHarnesses();
      setHarnesses(res.harnesses);
      notify(tr.toasts.configSaved, "info");
    } catch (err) {
      notify(formatIpcError(err), "error");
    }
  };

  const handleSetupAntigravitySkill = async (uninstall: boolean) => {
    try {
      const res = await humaApi.setupAntigravitySkill(uninstall);
      notify(`${res.action}: ${res.skillPath}`, "success");
    } catch (err) {
      notify(formatIpcError(err), "error");
    }
  };

  // Updater actions
  const handleCheckUpdates = async () => {
    try {
      const st = await humaApi.updateCheck(true);
      setUpdateState(st);
      if (st.phase === "available" || st.phase === "readyToRestart") {
        setUpdateModalOpen(true);
      } else if (st.phase === "upToDate") {
        notify(tr.settings.upToDate, "info");
      }
    } catch (err) {
      notify(formatIpcError(err), "error");
    }
  };

  const handleSnoozeUpdate = async () => {
    try {
      const st = await humaApi.updateSnooze(3);
      setUpdateState(st);
      setUpdateModalOpen(false);
      notify(tr.toasts.snoozed, "info");
    } catch (err) {
      notify(formatIpcError(err), "error");
    }
  };

  const handleSkipVersion = async (version: string) => {
    try {
      const st = await humaApi.updateSkipVersion(version);
      setUpdateState(st);
      setUpdateModalOpen(false);
      notify(tr.toasts.skipped(version), "info");
    } catch (err) {
      notify(formatIpcError(err), "error");
    }
  };

  const handleStartDownload = async () => {
    try {
      const st = await humaApi.updateDownload();
      setUpdateState(st);
    } catch (err) {
      notify(formatIpcError(err), "error");
    }
  };

  const handleCancelDownload = async () => {
    try {
      const st = await humaApi.updateCancel();
      setUpdateState(st);
    } catch (err) {
      notify(formatIpcError(err), "error");
    }
  };

  const handleRestartAndInstall = async () => {
    try {
      await humaApi.updateInstallAndRestart();
      setUpdateModalOpen(false);
    } catch (err) {
      notify(formatIpcError(err), "error");
    }
  };

  const handleOpenExternalUrl = (url: string) => {
    void humaApi.openExternalUrl(url).catch((err) => notify(formatIpcError(err), "error"));
  };

  const defaultRemoteName =
    remotes.find((r) => r.isDefault)?.name ?? config?.defaultRemote ?? null;

  return (
    <div className="app-shell">
      <TitleBar
        platform={bootstrap?.platform ?? "macos"}
        nav={nav}
        locale={locale}
        theme={theme}
        sidebarCollapsed={sidebarCollapsed}
        syncing={syncing || daemon?.state?.phase === "uploading"}
        updateState={updateState}
        tr={tr}
        onToggleSidebar={() => setSidebarCollapsed((c) => !c)}
        onOpenUpdateModal={() => setUpdateModalOpen(true)}
        onSnoozeUpdate={() => void handleSnoozeUpdate()}
        onSyncNow={() => void handleSyncNow()}
        onCycleTheme={handleCycleTheme}
        onToggleLanguage={handleToggleLanguageQuick}
      />

      <div className="shell-body">
        <Sidebar
          nav={nav}
          collapsed={sidebarCollapsed}
          sessionsCount={unifiedSessions.length}
          commitsCount={commits.length}
          remotesCount={remotes.length}
          daemon={daemon}
          defaultRemote={defaultRemoteName}
          appVersion={bootstrap?.appVersion ?? "0.3.0"}
          tr={tr}
          onSelectNav={setNav}
        />

        <main className="workspace">
          {nav === "overview" && (
            <OverviewView
              bootstrap={bootstrap}
              status={status}
              config={config}
              daemon={daemon}
              harnesses={harnesses}
              remotes={remotes}
              commits={commits}
              sessionCountsByHarness={sessionCountsByHarness}
              totalSessionsCount={unifiedSessions.length}
              locale={locale}
              tr={tr}
              busy={{ initializing, syncing, snapshotting, daemonOp }}
              onInitHuma={() => void handleInitHuma()}
              onSnapshotNow={() => void handleSnapshotAll()}
              onSyncNow={() => void handleSyncNow()}
              onTogglePauseDaemon={() => void handleTogglePauseDaemon()}
              onToggleRunDaemon={() => void handleToggleRunDaemon()}
              onNavigateRemotes={() => setNav("remotes")}
              onNavigateHistory={() => setNav("history")}
              onOpenAgentSessions={(harness) => {
                setSelectedAgent(harness);
                setNav("sessions");
              }}
              onJumpToCommit={(sha) => {
                setSelectedCommitSha(sha);
                setNav("history");
              }}
            />
          )}

          {nav === "sessions" && (
            <SessionsView
              sessionsData={sessionsData}
              harnesses={harnesses}
              selectedAgent={selectedAgent}
              selectedSessionKey={selectedSessionKey}
              locale={locale}
              tr={tr}
              onSelectAgent={setSelectedAgent}
              onSelectSessionKey={setSelectedSessionKey}
              onJumpToCommit={(shaOrShort) => {
                const match = commits.find(
                  (c) => c.sha === shaOrShort || c.shortSha === shaOrShort,
                );
                setSelectedCommitSha(match?.sha ?? shaOrShort);
                setNav("history");
              }}
              onSnapshotSession={handleSnapshotSession}
              onCopyText={handleCopyText}
              onNotify={notify}
              refreshToken={refreshToken}
            />
          )}

          {nav === "history" && (
            <HistoryView
              refs={gitRefs}
              commits={commits}
              hasMore={hasMoreCommits}
              selectedCommitSha={selectedCommitSha}
              locale={locale}
              tr={tr}
              busyOp={gitBusyOp}
              onSelectCommitSha={setSelectedCommitSha}
              onSnapshot={handleSnapshotAll}
              onPull={handlePull}
              onPush={handlePush}
              onSync={() => handleSyncNow()}
              onCreateCheckpoint={handleCreateCheckpoint}
              onSwitchBranch={handleSwitchBranch}
              onMergeRef={handleMergeRef}
              onLoadMore={handleLoadMoreCommits}
              onOpenSession={(projectFingerprint, sessionSlug) => {
                setSelectedAgent("all");
                setSelectedSessionKey(
                  projectFingerprint ? `${projectFingerprint}/${sessionSlug}` : sessionSlug,
                );
                setNav("sessions");
              }}
              onCopyText={handleCopyText}
              onNotify={notify}
              refreshToken={refreshToken}
            />
          )}

          {nav === "remotes" && (
            <RemotesView
              remotes={remotes}
              tools={tools}
              locale={locale}
              tr={tr}
              onRefreshRemotes={refreshRemotes}
              onSyncRemote={(remoteName) => handleSyncNow(remoteName)}
              onNotify={notify}
            />
          )}

          {nav === "settings" && (
            <SettingsView
              tab={settingsTab}
              bootstrap={bootstrap}
              config={config}
              autostart={autostart}
              harnesses={harnesses}
              updateState={updateState}
              languagePref={languagePref}
              theme={theme}
              tr={tr}
              onSelectTab={setSettingsTab}
              onUpdateConfig={handleUpdateConfig}
              onChangeLanguage={handleChangeLanguage}
              onChangeTheme={setTheme}
              onToggleAutostart={handleToggleAutostart}
              onInstallCli={handleInstallCli}
              onToggleHarness={handleToggleHarness}
              onRescanHarnesses={handleRescanHarnesses}
              onSetupAntigravitySkill={handleSetupAntigravitySkill}
              onCheckUpdates={handleCheckUpdates}
              onOpenUpdateModal={() => setUpdateModalOpen(true)}
              onCopyText={handleCopyText}
              onNotify={notify}
            />
          )}
        </main>
      </div>

      <UpdateModal
        open={updateModalOpen}
        updateState={updateState}
        daemonUploading={daemon?.state?.phase === "uploading"}
        locale={locale}
        tr={tr}
        onClose={() => setUpdateModalOpen(false)}
        onSnooze3Days={() => void handleSnoozeUpdate()}
        onSkipVersion={(ver) => void handleSkipVersion(ver)}
        onStartDownload={() => void handleStartDownload()}
        onCancelDownload={() => void handleCancelDownload()}
        onRestartAndInstall={() => void handleRestartAndInstall()}
        onLaterOnQuit={() => {
          setUpdateModalOpen(false);
          notify(tr.toasts.stagedOnQuit, "info");
        }}
        onOpenReleasePage={handleOpenExternalUrl}
      />

      <Toast toast={toast} />
    </div>
  );
}
