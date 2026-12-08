import { type KeyboardEvent, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { AgentIcon } from "../components/AgentIcon.tsx";
import { AgentSelect } from "../components/AgentSelect.tsx";
import {
  HumaBirdMark,
  IconBranch,
  IconCloudDownload,
  IconCloudflare,
  IconGoogleDrive,
  IconLocalFolderColor,
  IconOssCloud,
  IconRclone,
  IconS3Bucket,
  IconSync,
  IconWebDavNas,
} from "../components/Icons.tsx";
import {
  formatCompactCount,
  synthesizeFallbackHeatmap,
  type HeatmapMode,
} from "../lib/activity.ts";
import {
  filterConnectedAgents,
  filterDetectedAgents,
  shortenHomePath,
} from "../lib/agent-icons-data.ts";
import {
  formatRelativeTime,
  getHarnessMeta,
  type TranslationBundle,
} from "../lib/i18n.ts";
import { humaApi, stripAnsi, subscribeEvent } from "../lib/ipc.ts";
import {
  computeHonestSyncCoverage,
  computePullProgressPercent,
  fetchRemoteQuotaCached,
  formatOverviewPullStripText,
  formatQuotaBytes,
  getQuotaMeterSummary,
  invalidateCachedRemoteQuota,
  isDaemonPulling,
  isDaemonUploading,
  isQuotaSupportedRemote,
  resolveOverviewQuotaDisplay,
  resolvePopoverHeroMetric,
  type OverviewProviderIconKind,
} from "../lib/quota-helpers.ts";
import { formatRemoteDeviceLabel } from "../lib/session-helpers.ts";
import { resolveAutoMirrorMode, resolveAutoMirrorSupportsNative } from "./AgentsView.tsx";
import type {
  ActivityHeatmapReport,
  AppBootstrap,
  ConfiguredRemote,
  DaemonStatusReport,
  DetectedHarnessInfo,
  GitLogEntry,
  HarnessType,
  HumaConfig,
  Locale,
  NavView,
  RemoteQuotaReport,
  SessionSummary,
  StatusReport,
} from "../lib/types.ts";
import { ActivityHeatmap } from "../popover/ActivityHeatmap.tsx";
import { ActivityHistogram } from "../popover/ActivityHistogram.tsx";
import "../styles/overview-spotify.css";
import type { UnifiedSessionRow } from "./SessionsView.tsx";

const HEATMAP_WINDOW_DAYS = 182;

type ActivityTabId = HeatmapMode | "bars";

const ACTIVITY_TABS: ReadonlyArray<ActivityTabId> = ["daily", "weekly", "cumulative", "bars"];

export type OverviewRecentSession = SessionSummary | UnifiedSessionRow;

export interface OverviewViewProps<T extends OverviewRecentSession = SessionSummary> {
  bootstrap: AppBootstrap | null;
  status: StatusReport | null;
  config: HumaConfig | null;
  daemon: DaemonStatusReport | null;
  harnesses: DetectedHarnessInfo[];
  remotes: ConfiguredRemote[];
  defaultRemoteQuota: RemoteQuotaReport | null;
  commits: GitLogEntry[];
  sessions?: ReadonlyArray<UnifiedSessionRow>;
  recentSessions?: ReadonlyArray<T>;
  sessionCountsByHarness: Record<string, number>;
  totalSessionsCount: number;
  syncedSessionsCount?: number;
  refreshToken?: number;
  locale: Locale;
  tr: TranslationBundle;
  busy: {
    initializing: boolean;
    syncing: boolean;
    pulling?: boolean;
    snapshotting: boolean;
    daemonOp: boolean;
  };
  onInitHuma: () => void;
  onSnapshotNow: () => void;
  onSyncNow: () => void;
  onQuickSync?: () => void;
  onPullNow?: () => void;
  onQuickPull?: () => void;
  onTogglePauseDaemon: () => void;
  onToggleRunDaemon: () => void;
  onSelectNav?: (nav: NavView) => void;
  onNavigateRemotes: () => void;
  onNavigateHistory: () => void;
  onNavigateAgents: () => void;
  onNavigateSessions?: () => void;
  onOpenAgentSessions: (harness: HarnessType) => void;
  onOpenRemoteSessions?: (harness?: HarnessType | "all") => void;
  onOpenSession?: (session: T) => void;
  onJumpToCommit: (sha: string) => void;
}

function isSessionSummaryItem(item: OverviewRecentSession): item is SessionSummary {
  return "meta" in item && typeof item.meta === "object" && item.meta !== null;
}

function formatShortProjectLabel(projectName: string, humaHome?: string): string {
  const shortened = shortenHomePath(projectName, humaHome).trim();
  if (!shortened) return "";
  if (shortened.includes("/") || shortened.includes("\\")) {
    const trimmed = shortened.replace(/[\\/]+$/, "");
    const parts = trimmed.split(/[\\/]/).filter(Boolean);
    return parts[parts.length - 1] || shortened;
  }
  return shortened;
}

function renderOverviewProviderIcon(icon: OverviewProviderIconKind, size = 16) {
  switch (icon) {
    case "gdrive":
      return <IconGoogleDrive size={size} />;
    case "r2":
      return <IconCloudflare size={size + 1} />;
    case "s3":
      return <IconS3Bucket size={size} />;
    case "oss":
      return <IconOssCloud size={size} />;
    case "webdav":
      return <IconWebDavNas size={size} />;
    case "local":
      return <IconLocalFolderColor size={size} />;
    case "rclone":
      return <IconRclone size={size} />;
    case "git":
      return <IconBranch size={size} />;
  }
}

function formatStorageProviderTitle(
  icon: OverviewProviderIconKind | undefined,
  remote: ConfiguredRemote | null,
  isZh: boolean,
): string {
  if (!remote) return isZh ? "本地存储" : "Local Storage";
  switch (icon) {
    case "r2":
      return "Cloudflare R2";
    case "gdrive":
      return "Google Drive";
    case "s3":
      return "Amazon S3";
    case "oss":
      return isZh ? "阿里云 OSS" : "Aliyun OSS";
    case "webdav":
      return "WebDAV";
    case "local":
      return isZh ? "本地目录" : "Local Folder";
    case "rclone":
      return "rclone";
    case "git":
      return "Git";
    default:
      return remote.name;
  }
}

interface RecentSessionCardItem<T extends OverviewRecentSession> {
  id: string;
  title: string;
  harness: HarnessType;
  agentName: string;
  project: string;
  device: string;
  isRemote: boolean;
  turns: number;
  dlpCount: number;
  relTime: string;
  source: "recent" | "unified";
  rawRecent?: T;
  rawUnified?: UnifiedSessionRow;
}

export function OverviewView<T extends OverviewRecentSession = SessionSummary>({
  bootstrap,
  config,
  daemon,
  harnesses,
  remotes,
  defaultRemoteQuota,
  commits,
  sessions = [],
  recentSessions,
  sessionCountsByHarness,
  totalSessionsCount,
  syncedSessionsCount,
  refreshToken = 0,
  locale,
  tr,
  busy,
  onInitHuma,
  onSyncNow,
  onQuickSync,
  onPullNow,
  onQuickPull,
  onTogglePauseDaemon,
  onToggleRunDaemon,
  onSelectNav,
  onNavigateRemotes,
  onNavigateAgents,
  onNavigateSessions,
  onOpenAgentSessions,
  onOpenRemoteSessions,
  onOpenSession,
}: OverviewViewProps<T>) {
  const isZh = locale === "zh-CN";
  const [selectedHarness, setSelectedHarness] = useState<HarnessType | "all">("all");
  const [heatmapMode, setHeatmapMode] = useState<HeatmapMode>("daily");
  const [activityTab, setActivityTab] = useState<ActivityTabId>("daily");
  const [heatmapReport, setHeatmapReport] = useState<ActivityHeatmapReport | null>(null);
  const [liveQuotaOverride, setLiveQuotaOverride] = useState<RemoteQuotaReport | null>(null);

  const prevLastUploadAtRef = useRef<string | null | undefined>(undefined);
  const heatmapSeqRef = useRef(0);
  const heatmapCacheRef = useRef<Map<string, ActivityHeatmapReport>>(new Map());
  const selectedHarnessRef = useRef<HarnessType | "all">("all");
  const activityTabRefs = useRef<Array<HTMLButtonElement | null>>([]);
  selectedHarnessRef.current = selectedHarness;

  const triggerSync = onQuickSync ?? onSyncNow;
  const triggerPull = onQuickPull ?? onPullNow;

  const isPaused = Boolean(daemon?.state?.paused || daemon?.state?.phase === "paused");
  const isRunning = Boolean(daemon?.running);
  const cleanDaemonError = daemon?.state?.lastError
    ? stripAnsi(daemon.state.lastError).trim()
    : "";
  const isError = Boolean(daemon?.state?.phase === "error" || cleanDaemonError);
  const pullProgress = daemon?.state?.pullProgress ?? null;
  const uploadProgress = daemon?.state?.uploadProgress ?? null;
  const isPulling = Boolean(busy.pulling) || isDaemonPulling(daemon?.state);
  const isUploading = !isPulling && (busy.syncing || isDaemonUploading(daemon?.state));
  const pendingCommits = daemon?.state?.pendingUploadCommits ?? 0;
  const pendingUploadSessions = daemon?.state?.pendingUploadSessions ?? 0;

  const latestSyncIso = useMemo(() => {
    const up = daemon?.state?.lastUploadAt ?? null;
    const pull = daemon?.state?.lastPullAt ?? null;
    if (up && pull) {
      return Date.parse(pull) > Date.parse(up) ? pull : up;
    }
    return up || pull || null;
  }, [daemon?.state?.lastUploadAt, daemon?.state?.lastPullAt]);

  const lastSyncText = latestSyncIso
    ? formatRelativeTime(latestSyncIso, locale)
    : tr.daemon.never;

  const defaultRemote =
    remotes.find((r) => r.isDefault) ??
    (config?.defaultRemote ? remotes.find((r) => r.name === config.defaultRemote) : undefined) ??
    remotes[0] ??
    null;

  // Connected / detected agents pool (sorted by session count descending)
  const connectedAgents = useMemo(() => {
    const active = filterConnectedAgents(harnesses, sessionCountsByHarness);
    return [...active].sort(
      (a, b) => (sessionCountsByHarness[b.harness] ?? 0) - (sessionCountsByHarness[a.harness] ?? 0),
    );
  }, [harnesses, sessionCountsByHarness]);

  const filterAgents = useMemo(() => {
    if (connectedAgents.length > 0) return connectedAgents;
    const detected = filterDetectedAgents(harnesses, sessionCountsByHarness);
    return [...detected].sort(
      (a, b) => (sessionCountsByHarness[b.harness] ?? 0) - (sessionCountsByHarness[a.harness] ?? 0),
    );
  }, [connectedAgents, harnesses, sessionCountsByHarness]);

  // Top 5 sleek developer agent tiles (always include currently scoped harness if outside top 5)
  const featuredAgents = useMemo(() => {
    const top = connectedAgents.slice(0, 5);
    if (
      selectedHarness !== "all" &&
      !top.some((a) => a.harness === selectedHarness)
    ) {
      const scoped = connectedAgents.find((a) => a.harness === selectedHarness);
      if (scoped && top.length > 0) {
        return [...top.slice(0, 4), scoped];
      }
    }
    return top;
  }, [connectedAgents, selectedHarness]);

  // Per-harness SWR heatmap loader (0ms instant switching)
  const fetchHeatmap = useCallback(async (harness: HarnessType | "all") => {
    const seq = ++heatmapSeqRef.current;
    try {
      const report = await humaApi.getActivityHeatmap({
        harness: harness === "all" ? null : harness,
        days: HEATMAP_WINDOW_DAYS,
      });
      heatmapCacheRef.current.set(harness, report);
      if (heatmapSeqRef.current === seq) {
        setHeatmapReport(report);
      }
    } catch {
      if (heatmapSeqRef.current === seq && !heatmapCacheRef.current.has(harness)) {
        setHeatmapReport(null);
      }
    }
  }, []);

  // Revalidate active harness heatmap on mount and whenever underlying data refreshes
  useEffect(() => {
    void fetchHeatmap(selectedHarnessRef.current);
  }, [
    fetchHeatmap,
    refreshToken,
    daemon?.state?.lastUploadAt,
    daemon?.state?.lastPullAt,
    commits.length,
  ]);

  const handleSelectHarness = useCallback(
    (next: HarnessType | "all") => {
      if (next === selectedHarnessRef.current) return;
      setSelectedHarness(next);
      const cached = heatmapCacheRef.current.get(next);
      if (cached) {
        setHeatmapReport(cached);
      }
      void fetchHeatmap(next);
    },
    [fetchHeatmap],
  );

  // Reset selectedHarness back to "all" if agent is disconnected & removed from pool
  useEffect(() => {
    if (
      selectedHarness !== "all" &&
      filterAgents.length > 0 &&
      !filterAgents.some((agent) => agent.harness === selectedHarness)
    ) {
      setSelectedHarness("all");
      const cachedAll = heatmapCacheRef.current.get("all");
      if (cachedAll) {
        setHeatmapReport(cachedAll);
      }
      void fetchHeatmap("all");
    }
  }, [selectedHarness, filterAgents, fetchHeatmap]);

  const effectiveHeatmap = useMemo(() => {
    if (
      heatmapReport &&
      (heatmapReport.harness ?? "all") === (selectedHarness === "all" ? "all" : selectedHarness)
    ) {
      return heatmapReport;
    }
    const cached = heatmapCacheRef.current.get(selectedHarness);
    if (cached) {
      return cached;
    }
    return synthesizeFallbackHeatmap(sessions, selectedHarness, HEATMAP_WINDOW_DAYS);
  }, [heatmapReport, sessions, selectedHarness]);

  // Clear local quota override whenever parent supplies a fresh report for the default remote
  useEffect(() => {
    setLiveQuotaOverride(null);
  }, [defaultRemote?.name, defaultRemoteQuota?.measuredAt]);

  const refreshDefaultQuotaSilently = useCallback(async (remote: ConfiguredRemote | null) => {
    if (!remote || !isQuotaSupportedRemote(remote)) return;
    invalidateCachedRemoteQuota(remote.name);
    try {
      const { report } = await fetchRemoteQuotaCached(
        remote.name,
        (name, opts) => humaApi.getRemoteQuota(name, opts),
        { forceRefresh: true },
      );
      setLiveQuotaOverride(report);
    } catch {
      // Keep existing displayed quota intact without flicker
    }
  }, []);

  // Subscribe to backend `quota:invalidated` events so Overview updates without flicker
  useEffect(() => {
    let active = true;
    let unlisten: (() => void) | null = null;
    void subscribeEvent("quota:invalidated", (payload) => {
      if (!active || !defaultRemote) return;
      if (payload?.remoteName && payload.remoteName !== defaultRemote.name) return;
      void refreshDefaultQuotaSilently(defaultRemote);
    }).then((fn) => {
      if (!active) {
        fn();
      } else {
        unlisten = fn;
      }
    });
    return () => {
      active = false;
      unlisten?.();
    };
  }, [defaultRemote, refreshDefaultQuotaSilently]);

  // Refresh cached quota cleanly whenever `daemon.state.lastUploadAt` advances
  useEffect(() => {
    const nextUploadAt = daemon?.state?.lastUploadAt ?? null;
    if (prevLastUploadAtRef.current === undefined) {
      prevLastUploadAtRef.current = nextUploadAt;
      return;
    }
    if (nextUploadAt && nextUploadAt !== prevLastUploadAtRef.current) {
      prevLastUploadAtRef.current = nextUploadAt;
      void refreshDefaultQuotaSilently(defaultRemote);
    }
  }, [daemon?.state?.lastUploadAt, defaultRemote, refreshDefaultQuotaSilently]);

  const effectiveDefaultQuota =
    liveQuotaOverride && defaultRemote && liveQuotaOverride.remoteName === defaultRemote.name
      ? liveQuotaOverride
      : defaultRemoteQuota;

  const activeQuotaSummary =
    defaultRemote &&
    effectiveDefaultQuota &&
    effectiveDefaultQuota.supported &&
    effectiveDefaultQuota.remoteName === defaultRemote.name
      ? getQuotaMeterSummary(effectiveDefaultQuota)
      : null;

  const quotaDisplay = resolveOverviewQuotaDisplay(
    defaultRemote,
    effectiveDefaultQuota,
    activeQuotaSummary,
    tr,
  );

  const scopedSessions = useMemo(
    () =>
      selectedHarness === "all"
        ? sessions
        : sessions.filter((s) => s.harness === selectedHarness),
    [sessions, selectedHarness],
  );

  // Lookup map for canonical display names from detected harnesses (e.g. "agy-cli" -> "Antigravity CLI")
  const harnessDisplayNameMap = useMemo(() => {
    const map = new Map<string, string>();
    for (const h of harnesses) {
      if (h.displayName) map.set(h.harness, h.displayName);
    }
    return map;
  }, [harnesses]);

  const resolveAgentDisplayName = useCallback(
    (harness: HarnessType) =>
      harnessDisplayNameMap.get(harness) || getHarnessMeta(harness).displayName,
    [harnessDisplayNameMap],
  );

  // Lookup index from unified sessions so `recentSessions` cards show rich cross-device & DLP metadata
  const unifiedLookup = useMemo(() => {
    const byId = new Map<string, UnifiedSessionRow>();
    const bySlug = new Map<string, UnifiedSessionRow>();
    for (const row of sessions) {
      if (row.sessionId) byId.set(row.sessionId, row);
      bySlug.set(`${row.projectFingerprint}/${row.slug}`, row);
    }
    return { byId, bySlug };
  }, [sessions]);

  // Section 1: 2x3 Recent Sessions grid (prefers explicit `recentSessions`, falls back to `sessions`)
  const recentCardItems = useMemo<RecentSessionCardItem<T>[]>(() => {
    const localDeviceLabel = (config?.deviceName || config?.deviceId || "").trim();
    const humaHome = bootstrap?.humaHome;

    if (recentSessions && recentSessions.length > 0) {
      const matchingRecent = recentSessions.filter((item) => {
        if (selectedHarness === "all") return true;
        const harness = isSessionSummaryItem(item) ? item.meta.sourceHarness : item.harness;
        return harness === selectedHarness;
      });
      if (matchingRecent.length > 0) {
        return matchingRecent.slice(0, 6).map((item, idx) => {
          if (isSessionSummaryItem(item)) {
            const harness = item.meta.sourceHarness;
            const agentName = resolveAgentDisplayName(harness);
            const matched =
              (item.sessionId ? unifiedLookup.byId.get(item.sessionId) : undefined) ??
              unifiedLookup.bySlug.get(`${item.projectFingerprint}/${item.meta.slug}`);
            const title = (item.meta.title || item.meta.slug || agentName).trim();
            const project = formatShortProjectLabel(item.projectName, humaHome);
            const isRemote = Boolean(matched?.isCrossDevice);
            const remoteLabel = matched ? formatRemoteDeviceLabel(matched) : "";
            const device = (
              remoteLabel ||
              item.originDeviceId ||
              item.meta.sourceDevice ||
              localDeviceLabel
            ).trim();
            const turns = Math.max(0, matched?.turnsCount ?? item.turnCount ?? 0);
            const dlpCount = Math.max(
              0,
              matched?.dlpRedactionsCount ?? item.dlpRedactionsCount ?? 0,
            );
            const ts = item.lastTurnAt || item.meta.updatedAt;
            return {
              id: item.sessionId || `${item.projectFingerprint}/${item.meta.slug}-${idx}`,
              title,
              harness,
              agentName,
              project,
              device,
              isRemote,
              turns,
              dlpCount,
              relTime: ts ? formatRelativeTime(ts, locale) : "",
              source: "recent" as const,
              rawRecent: item,
            };
          }
          const agentName = resolveAgentDisplayName(item.harness);
          const title = (item.title || item.slug || agentName).trim();
          const project = formatShortProjectLabel(item.projectName, humaHome);
          const remoteLabel = formatRemoteDeviceLabel(item);
          const device = (
            remoteLabel ||
            item.primaryRemoteDevice ||
            item.originDeviceId ||
            localDeviceLabel
          ).trim();
          return {
            id: item.key || `${item.projectFingerprint}/${item.slug}-${idx}`,
            title,
            harness: item.harness,
            agentName,
            project,
            device,
            isRemote: item.isCrossDevice,
            turns: Math.max(0, item.turnsCount || 0),
            dlpCount: Math.max(0, item.dlpRedactionsCount || 0),
            relTime: item.updatedAt ? formatRelativeTime(item.updatedAt, locale) : "",
            source: "recent" as const,
            rawRecent: item,
          };
        });
      }
    }

    if (scopedSessions.length === 0) return [];
    const sorted = [...scopedSessions].sort((a, b) => (b.updatedAtMs || 0) - (a.updatedAtMs || 0));
    return sorted.slice(0, 6).map((row) => {
      const agentName = resolveAgentDisplayName(row.harness);
      const title = (row.title || row.slug || agentName).trim();
      const project = formatShortProjectLabel(row.projectName, humaHome);
      const remoteLabel = formatRemoteDeviceLabel(row);
      const device = (
        remoteLabel ||
        row.primaryRemoteDevice ||
        row.originDeviceId ||
        localDeviceLabel
      ).trim();
      return {
        id: row.key,
        title,
        harness: row.harness,
        agentName,
        project,
        device,
        isRemote: row.isCrossDevice,
        turns: Math.max(0, row.turnsCount || 0),
        dlpCount: Math.max(0, row.dlpRedactionsCount || 0),
        relTime: row.updatedAt ? formatRelativeTime(row.updatedAt, locale) : "",
        source: "unified" as const,
        rawUnified: row,
      };
    });
  }, [
    recentSessions,
    scopedSessions,
    selectedHarness,
    unifiedLookup,
    resolveAgentDisplayName,
    config?.deviceName,
    config?.deviceId,
    bootstrap?.humaHome,
    locale,
  ]);

  const handleOpenRecentCard = useCallback(
    (item: RecentSessionCardItem<T>) => {
      if (item.source === "recent" && item.rawRecent && onOpenSession) {
        onOpenSession(item.rawRecent);
        return;
      }
      if (item.rawUnified) {
        onOpenAgentSessions(item.harness);
        if (typeof window !== "undefined") {
          const targetSession = item.rawUnified;
          requestAnimationFrame(() => {
            window.dispatchEvent(
              new CustomEvent("huma:open-session", { detail: { session: targetSession } }),
            );
          });
        }
        return;
      }
      onOpenAgentSessions(item.harness);
    },
    [onOpenSession, onOpenAgentSessions],
  );

  const handleViewAllSessions = useCallback(() => {
    if (selectedHarness !== "all") {
      onOpenAgentSessions(selectedHarness);
      return;
    }
    if (onNavigateSessions) {
      onNavigateSessions();
      return;
    }
    if (onSelectNav) {
      onSelectNav("sessions");
      return;
    }
    (onOpenAgentSessions as (harness: HarnessType | "all") => void)("all");
  }, [selectedHarness, onOpenAgentSessions, onNavigateSessions, onSelectNav]);

  const scopedTotal =
    selectedHarness === "all"
      ? totalSessionsCount
      : sessions.length > 0
        ? scopedSessions.length
        : (sessionCountsByHarness[selectedHarness] ?? 0);

  const scopedLocallySynced = useMemo(() => {
    if (selectedHarness === "all") {
      return syncedSessionsCount ?? totalSessionsCount;
    }
    if (sessions.length > 0) {
      return scopedSessions.filter((s) => s.state === "synced").length;
    }
    return sessionCountsByHarness[selectedHarness] ?? 0;
  }, [
    selectedHarness,
    syncedSessionsCount,
    totalSessionsCount,
    sessions.length,
    scopedSessions,
    sessionCountsByHarness,
  ]);

  const scopedRemoteSessionsCount = useMemo(
    () => scopedSessions.filter((s) => s.isCrossDevice).length,
    [scopedSessions],
  );
  const remoteSessionsCount =
    selectedHarness === "all"
      ? Math.max(daemon?.state?.remoteSessionsCount ?? 0, scopedRemoteSessionsCount)
      : scopedRemoteSessionsCount;

  const pullPct = computePullProgressPercent(pullProgress);
  const pullStripText = formatOverviewPullStripText(pullProgress, tr);

  const syncCoverage = useMemo(
    () =>
      computeHonestSyncCoverage({
        scopedTotal,
        scopedLocallySynced,
        isAllScope: selectedHarness === "all",
        hasCloudRemote: Boolean(defaultRemote),
        pendingUploadCommits: pendingCommits,
        pendingUploadSessions,
      }),
    [
      scopedTotal,
      scopedLocallySynced,
      selectedHarness,
      defaultRemote,
      pendingCommits,
      pendingUploadSessions,
    ],
  );

  const selectedAgentInfo =
    selectedHarness === "all"
      ? null
      : filterAgents.find((a) => a.harness === selectedHarness) ?? null;

  const scopeTitle =
    selectedHarness === "all"
      ? tr.popover.allAgentsTitle
      : selectedAgentInfo?.displayName || getHarnessMeta(selectedHarness).displayName;

  const heroMetric = useMemo(
    () =>
      resolvePopoverHeroMetric(
        {
          syncCoverage,
          scopedTotal,
          isAllScope: selectedHarness === "all",
          isUploading,
          isPulling,
          isError,
          uploadProgress,
          pullProgress,
          pendingUploadSessions,
          remoteSessionsCount,
          quotaSummary: activeQuotaSummary,
          quotaSubtitle: quotaDisplay.subtitle,
        },
        tr,
      ),
    [
      syncCoverage,
      scopedTotal,
      selectedHarness,
      isUploading,
      isPulling,
      isError,
      uploadProgress,
      pullProgress,
      pendingUploadSessions,
      remoteSessionsCount,
      activeQuotaSummary,
      quotaDisplay.subtitle,
      tr,
    ],
  );

  // Storage card display values (matching comp-01 / comp-06)
  const storageProviderName = formatStorageProviderTitle(
    quotaDisplay.providerBadge?.icon,
    defaultRemote,
    isZh,
  );
  const storageUsedText = useMemo(() => {
    if (!defaultRemote) return isZh ? "仅本机保存" : "Local only";
    if (effectiveDefaultQuota && activeQuotaSummary) {
      return formatQuotaBytes(effectiveDefaultQuota.totalUsedBytes);
    }
    return defaultRemote.name;
  }, [defaultRemote, effectiveDefaultQuota, activeQuotaSummary, isZh]);

  const storageCapText = useMemo(() => {
    if (!defaultRemote) return "";
    if (!activeQuotaSummary) {
      return defaultRemote.hasEncryptionPassphrase
        ? isZh
          ? "端到端加密"
          : "E2EE"
        : isQuotaSupportedRemote(defaultRemote)
          ? "—"
          : tr.popover.quotaLocal;
    }
    if (activeQuotaSummary.capBytes) {
      const capStr = formatQuotaBytes(activeQuotaSummary.capBytes);
      if (activeQuotaSummary.displayPercent !== null) {
        const pct = activeQuotaSummary.displayPercent;
        const pctStr = pct >= 10 || pct === 0 ? `${Math.round(pct)}%` : `${pct.toFixed(1)}%`;
        return `/ ${capStr} (${pctStr})`;
      }
      return `/ ${capStr}`;
    }
    if (activeQuotaSummary.providerUnlimited) {
      return tr.popover.quotaUnlimited;
    }
    return "";
  }, [defaultRemote, activeQuotaSummary, isZh, tr]);

  const storageBarPct = activeQuotaSummary ? Math.min(100, Math.max(0, activeQuotaSummary.barPercent)) : 0;
  const storageBarTone = activeQuotaSummary?.tone ?? "normal";

  const handleSelectActivityTab = useCallback((tab: ActivityTabId) => {
    setActivityTab(tab);
    if (tab !== "bars") {
      setHeatmapMode(tab);
    }
  }, []);

  const handleActivityTabKeyDown = (ev: KeyboardEvent<HTMLButtonElement>, tabIdx: number) => {
    let nextIdx = tabIdx;
    switch (ev.key) {
      case "ArrowLeft":
        nextIdx = (tabIdx - 1 + ACTIVITY_TABS.length) % ACTIVITY_TABS.length;
        break;
      case "ArrowRight":
        nextIdx = (tabIdx + 1) % ACTIVITY_TABS.length;
        break;
      case "Home":
        nextIdx = 0;
        break;
      case "End":
        nextIdx = ACTIVITY_TABS.length - 1;
        break;
      default:
        return;
    }
    ev.preventDefault();
    handleSelectActivityTab(ACTIVITY_TABS[nextIdx]);
    activityTabRefs.current[nextIdx]?.focus();
  };

  const renderHeaderSubtitle = () => {
    if (cleanDaemonError) {
      return (
        <p className="ov-header-subtitle is-error truncate" title={cleanDaemonError}>
          {isZh ? `同步异常：${cleanDaemonError}` : `Sync error: ${cleanDaemonError}`}
        </p>
      );
    }
    if (isPulling) {
      return (
        <p className="ov-header-subtitle tabular truncate" title={pullStripText}>
          {pullStripText}
        </p>
      );
    }
    if (isUploading) {
      const detail =
        uploadProgress && uploadProgress.totalObjects > 0
          ? `${uploadProgress.completedObjects}/${uploadProgress.totalObjects}`
          : heroMetric.rightMeta;
      return (
        <p className="ov-header-subtitle tabular truncate">
          {isZh ? "正在同步会话至云端" : "Syncing sessions to cloud"}
          {detail ? ` · ${detail}` : "…"}
        </p>
      );
    }

    const scopePrefix = selectedHarness !== "all" ? `${scopeTitle} · ` : "";

    if (!defaultRemote) {
      return (
        <p className="ov-header-subtitle tabular">
          {scopePrefix}
          {isZh
            ? `${scopedTotal} 条本地会话已就绪，尚未挂载云端上游`
            : `${scopedTotal} local ${scopedTotal === 1 ? "session" : "sessions"} ready — no cloud remote mounted`}
        </p>
      );
    }

    if (!isRunning || isPaused) {
      return (
        <p className="ov-header-subtitle tabular">
          {scopePrefix}
          {isZh
            ? `${scopedTotal} 条会话已就绪 · 自动同步${!isRunning ? "已停止" : "已暂停"}`
            : `${scopedTotal} ${scopedTotal === 1 ? "session" : "sessions"} ready · Auto-sync ${!isRunning ? "stopped" : "paused"}`}
          {" · "}
          <button
            type="button"
            className="ov-subtitle-action chrome"
            disabled={busy.daemonOp}
            onClick={!isRunning ? onToggleRunDaemon : onTogglePauseDaemon}
          >
            {!isRunning ? tr.daemon.start : tr.daemon.resume}
          </button>
        </p>
      );
    }

    if (syncCoverage.hasPendingWork) {
      const pendingDetail =
        heroMetric.rightMeta ||
        tr.popover.pendingCount(
          syncCoverage.cloudPendingSessions || syncCoverage.localPendingSessions,
        );
      return (
        <p className="ov-header-subtitle tabular">
          {scopePrefix}
          {isZh
            ? `${scopedTotal} 条会话已就绪，${pendingDetail}`
            : `${scopedTotal} ${scopedTotal === 1 ? "session" : "sessions"} ready · ${pendingDetail}`}
        </p>
      );
    }

    if (isZh) {
      return (
        <p className="ov-header-subtitle tabular">
          {scopePrefix}
          {scopedTotal} 条
          {remoteSessionsCount > 0 ? (
            onOpenRemoteSessions ? (
              <button
                type="button"
                className="ov-remote-sessions-link"
                title={tr.overview.remoteSessionsLink(remoteSessionsCount)}
                onClick={() => onOpenRemoteSessions(selectedHarness)}
              >
                跨设备
              </button>
            ) : (
              "跨设备"
            )
          ) : (
            ""
          )}
          会话已就绪，上次同步 {lastSyncText}
        </p>
      );
    }

    return (
      <p className="ov-header-subtitle tabular">
        {scopePrefix}
        {scopedTotal}{" "}
        {remoteSessionsCount > 0 ? (
          onOpenRemoteSessions ? (
            <>
              <button
                type="button"
                className="ov-remote-sessions-link"
                title={tr.overview.remoteSessionsLink(remoteSessionsCount)}
                onClick={() => onOpenRemoteSessions(selectedHarness)}
              >
                cross-device
              </button>{" "}
            </>
          ) : (
            "cross-device "
          )
        ) : (
          ""
        )}
        {scopedTotal === 1 ? "session" : "sessions"} ready, last synced {lastSyncText}
      </p>
    );
  };

  return (
    <div className="page-scroll overview-surface">
      <div className="page-wrap ov-page-wrap">
        {bootstrap && !bootstrap.initialized && (
          <div className="onboarding-banner ov-onboarding-banner">
            <div style={{ minWidth: 0 }}>
              <div className="ov-onboarding-title">{tr.onboarding.title}</div>
              <div className="ov-onboarding-desc">{tr.onboarding.desc}</div>
            </div>
            <button
              type="button"
              className="btn btn-primary chrome ov-sync-primary-btn"
              onClick={onInitHuma}
              disabled={busy.initializing}
            >
              {busy.initializing ? tr.onboarding.initializing : tr.onboarding.action}
            </button>
          </div>
        )}

        {/* Confident Display Header — Crisp Monochrome CTA */}
        <header className="page-header ov-header">
          <div className="ov-header-lead">
            <h1 className="page-title ov-display-title">{tr.nav.overview}</h1>
            {renderHeaderSubtitle()}
          </div>

          <div className="ov-header-actions">
            {filterAgents.length > 0 && (
              <>
                <AgentSelect
                  searchable
                  className="ov-agent-select"
                  value={selectedHarness}
                  agents={filterAgents}
                  countsByAgent={sessionCountsByHarness}
                  totalCount={sessions.length || totalSessionsCount}
                  allLabel={tr.sessions.allAgents}
                  ariaLabel={tr.sessions.filterByAgent}
                  searchPlaceholder={tr.sessions.agentSearchPlaceholder}
                  emptySearchLabel={tr.sessions.agentSearchEmpty}
                  allIcon={
                    <span className="huma-inline-mark huma-inline-mark-xs" aria-hidden="true">
                      <HumaBirdMark size={12} />
                    </span>
                  }
                  maxHeight={266}
                  onChange={handleSelectHarness}
                />

                {selectedHarness !== "all" && (
                  <button
                    type="button"
                    className="ov-agent-reset-btn chrome"
                    title={tr.sessions.allAgents}
                    onClick={() => handleSelectHarness("all")}
                  >
                    <span>{tr.popover.overviewTab}</span>
                  </button>
                )}
              </>
            )}

            {defaultRemote && triggerPull ? (
              <button
                type="button"
                className="ov-secondary-pill chrome"
                data-kubai-trigger
                onClick={triggerPull}
                disabled={Boolean(busy.pulling) || busy.syncing || isPulling}
              >
                {(busy.pulling || isPulling) && <IconSync size={13} className="spin" />}
                <span>
                  {busy.pulling || isPulling ? tr.daemon.pullingCloudBtn : tr.daemon.pullCloudBtn}
                </span>
              </button>
            ) : (
              <button
                type="button"
                className="ov-secondary-pill chrome"
                onClick={onNavigateRemotes}
              >
                <span>{defaultRemote ? tr.overview.configureDest : tr.overview.mountFirst}</span>
              </button>
            )}

            <button
              type="button"
              className="btn btn-primary chrome ov-sync-primary-btn"
              data-kubai-trigger
              onClick={triggerSync}
              disabled={busy.syncing || Boolean(busy.pulling)}
            >
              <IconSync size={14} className={busy.syncing || isUploading ? "spin" : undefined} />
              <span>{busy.syncing ? tr.top.syncing : tr.top.syncNow}</span>
            </button>
          </div>
        </header>

        {/* Live Pull Progress Strip (shown only while actively pulling from cloud) */}
        {isPulling && (
          <div className="ov-pull-strip" role="status" aria-live="polite">
            <div className="ov-pull-strip-head">
              <span className="ov-pull-strip-copy truncate" title={pullStripText}>
                <IconCloudDownload size={13} className="ov-pull-strip-icon" />
                <span className="tabular truncate">{pullStripText}</span>
              </span>
              {pullPct !== null && (
                <span className="ov-pull-strip-pct mono tabular">{pullPct}%</span>
              )}
            </div>
            <div className="ov-pull-progress-track" aria-hidden="true">
              <span
                className={`ov-pull-progress-fill ${pullPct === null ? "indeterminate" : ""}`}
                style={pullPct !== null ? { width: `${pullPct}%` } : undefined}
              />
            </div>
          </div>
        )}

        {/* Compact 1-Row Quickstart Strip (Only shown until agents + cloud remote are both ready) */}
        {bootstrap?.initialized && (!defaultRemote || connectedAgents.length === 0) && (
          <div className="ov-quickstart-bar" role="region" aria-label={isZh ? "快速配置指引" : "Quick setup"}>
            <div className="ov-qs-steps">
              <span className={`ov-qs-step ${connectedAgents.length > 0 ? "is-done" : "is-todo"}`}>
                {connectedAgents.length > 0
                  ? isZh
                    ? `✓ 已接入 ${connectedAgents.length} 个 Agent`
                    : `✓ ${connectedAgents.length} agents connected`
                  : isZh
                    ? "1. 选择本地 AI 工具"
                    : "1. Connect local AI tools"}
              </span>
              <span className="ov-qs-sep" aria-hidden="true">→</span>
              <span className={`ov-qs-step ${defaultRemote ? "is-done" : "is-todo"}`}>
                {defaultRemote
                  ? isZh
                    ? `✓ 已挂载 ${defaultRemote.name}`
                    : `✓ ${defaultRemote.name} mounted`
                  : isZh
                    ? "挂载云盘即可跨设备同步"
                    : "Mount personal cloud storage to sync across devices"}
              </span>
            </div>
            <button
              type="button"
              className="ov-secondary-pill ov-qs-btn chrome"
              onClick={connectedAgents.length === 0 ? onNavigateAgents : onNavigateRemotes}
            >
              {connectedAgents.length === 0
                ? isZh
                  ? "去接入 Agent →"
                  : "Connect Agents →"
                : isZh
                  ? "去挂载云盘 →"
                  : "Mount Cloud →"}
            </button>
          </div>
        )}

        {/* Section 1: Recent Sessions (2x3 borderless cards, zero play buttons) */}
        <section className="ov-section" aria-label={tr.overview.jumpBackIn}>
          <div className="ov-section-head">
            <h2 className="ov-section-heading">{tr.overview.jumpBackIn}</h2>
            <button
              type="button"
              className={`ov-section-link chrome tabular${selectedHarness !== "all" ? " ov-scope-sessions-link" : ""}`}
              onClick={handleViewAllSessions}
            >
              {isZh ? `查看全部 ${scopedTotal} 条 →` : `View all ${scopedTotal} →`}
            </button>
          </div>

          {recentCardItems.length === 0 ? (
            <div className="ov-empty-card">
              <div className="ov-empty-title">
                {isZh ? "暂无最近会话" : "No recent sessions yet"}
              </div>
              <div className="ov-empty-desc">
                {isZh
                  ? "开启本地 Agent 对话或点击右上角「立即同步」后，最近会话会出现在这里。"
                  : "Start a local agent session or click Sync Now to see recent sessions here."}
              </div>
            </div>
          ) : (
            <div className="ov-jump-grid">
              {recentCardItems.map((item) => (
                <button
                  key={item.id}
                  type="button"
                  className="ov-jump-card"
                  title={item.title}
                  onClick={() => handleOpenRecentCard(item)}
                >
                  <span className="ov-jump-tile" aria-hidden="true">
                    <AgentIcon harness={item.harness} variant="bare" size={20} />
                  </span>
                  <span className="ov-jump-copy">
                    <span className="ov-jump-top">
                      <span className="ov-jump-title truncate">{item.title}</span>
                      <span className="ov-jump-open" aria-hidden="true">
                        {isZh ? "查看 / 还原 ↗" : "View / Restore ↗"}
                      </span>
                    </span>
                    <span className="ov-jump-meta tabular">
                      <span className="ov-meta-agent">{item.agentName}</span>
                      {item.project && (
                        <>
                          <span className="ov-meta-sep" aria-hidden="true">
                            ·
                          </span>
                          <span className="ov-meta-project truncate">{item.project}</span>
                        </>
                      )}
                      {item.device && (
                        <>
                          <span className="ov-meta-sep" aria-hidden="true">
                            ·
                          </span>
                          <span
                            className={`ov-meta-device truncate${item.isRemote ? " is-remote" : ""}`}
                          >
                            {item.device}
                          </span>
                        </>
                      )}
                      {item.turns > 0 ? (
                        <>
                          <span className="ov-meta-sep" aria-hidden="true">
                            ·
                          </span>
                          <span className="ov-meta-turns">
                            {isZh ? `${item.turns} 轮` : `${item.turns} turns`}
                          </span>
                        </>
                      ) : item.relTime ? (
                        <>
                          <span className="ov-meta-sep" aria-hidden="true">
                            ·
                          </span>
                          <span className="ov-meta-turns">{item.relTime}</span>
                        </>
                      ) : null}
                      {item.dlpCount > 0 && (
                        <span className="ov-meta-dlp">· DLP {item.dlpCount}</span>
                      )}
                    </span>
                  </span>
                </button>
              ))}
            </div>
          )}
        </section>

        {/* Section 2: Connected Agents (Compact 5-column developer tiles) */}
        <section
          className="ov-section"
          aria-label={isZh ? "已接入 Agent" : "Connected Agents"}
        >
          <div className="ov-section-head">
            <h2 className="ov-section-heading">
              {isZh ? "已接入 Agent" : "Connected Agents"}
            </h2>
            <button
              type="button"
              className="ov-section-link chrome tabular"
              onClick={onNavigateAgents}
            >
              {connectedAgents.length > 0
                ? isZh
                  ? `管理全部 ${connectedAgents.length} 个 →`
                  : `Manage all ${connectedAgents.length} →`
                : `${tr.agents.chooseAgentsBtn} →`}
            </button>
          </div>

          {connectedAgents.length === 0 ? (
            <div className="ov-empty-card">
              <div className="ov-empty-title">{tr.agents.overviewEmptyConnectedTitle}</div>
              <div className="ov-empty-desc">{tr.agents.overviewEmptyConnectedDesc}</div>
              <button
                type="button"
                className="btn btn-sm btn-primary chrome ov-sync-primary-btn"
                style={{ marginTop: 12 }}
                onClick={onNavigateAgents}
              >
                {tr.agents.chooseAgentsBtn}
              </button>
            </div>
          ) : (
            <div className="ov-agents-grid">
              {featuredAgents.map((agent) => {
                const vis = getHarnessMeta(agent.harness);
                const count = sessionCountsByHarness[agent.harness] ?? 0;
                const needsRestart = Boolean(agent.pendingAntigravityRestart);
                const mirrorMode = resolveAutoMirrorMode(agent);
                const supportsNative = resolveAutoMirrorSupportsNative(agent);
                const isCrossAgent = mirrorMode === "cross-agent";
                const isSameTool = mirrorMode === "same-harness";
                const isScoped = selectedHarness === agent.harness;
                const pathTip = agent.dataDir
                  ? shortenHomePath(agent.dataDir, bootstrap?.humaHome)
                  : undefined;
                const modeSuffix = needsRestart
                  ? isZh
                    ? "需重启"
                    : "restart"
                  : isCrossAgent
                    ? isZh
                      ? "跨 Agent"
                      : "cross-agent"
                    : isSameTool
                      ? isZh
                        ? "同工具"
                        : "same-tool"
                      : supportsNative
                        ? isZh
                          ? "仅备份"
                          : "backup only"
                        : isZh
                          ? "仅备份"
                          : "backup only";
                const dotToneClass = needsRestart
                  ? " is-restart"
                  : isCrossAgent
                    ? " is-cross"
                    : isSameTool
                      ? ""
                      : " is-muted";
                const subToneClass = needsRestart
                  ? " is-restart"
                  : isCrossAgent
                    ? " is-cross"
                    : "";
                const statusTitle = needsRestart
                  ? isZh
                    ? "需重启生效"
                    : "Restart required"
                  : isCrossAgent
                    ? isZh
                      ? "跨 Agent 自动镜像"
                      : "Cross-Agent auto-mirror"
                    : isSameTool
                      ? isZh
                        ? "同工具自动同步"
                        : "Same-tool auto-sync"
                      : isZh
                        ? "仅加密备份"
                        : "Encrypted backup only";
                return (
                  <button
                    key={agent.harness}
                    type="button"
                    className={`ov-agent-tile${isScoped ? " is-scoped" : ""}`}
                    title={pathTip}
                    onClick={onNavigateAgents}
                  >
                    <span className="ov-agent-tile-head">
                      <span className="ov-agent-tile-icon" aria-hidden="true">
                        <AgentIcon harness={agent.harness} variant="bare" size={20} />
                      </span>
                      <span
                        className={`ov-agent-tile-dot${dotToneClass}`}
                        title={statusTitle}
                        aria-label={statusTitle}
                      />
                    </span>

                    <span className="ov-agent-tile-copy">
                      <span className="ov-agent-tile-name truncate">
                        {agent.displayName || vis.displayName}
                      </span>
                      <span
                        className={`ov-agent-tile-sub truncate tabular${subToneClass}`}
                      >
                        {isZh
                          ? `${count} 会话 · ${modeSuffix}`
                          : `${count} ${count === 1 ? "session" : "sessions"} · ${modeSuffix}`}
                      </span>
                    </span>
                  </button>
                );
              })}
            </div>
          )}
        </section>

        {/* Section 3: Calm Activity & Storage Pulse */}
        <section
          className="ov-section"
          aria-label={isZh ? "活跃与存储" : "Activity & Storage"}
        >
          <div className="ov-section-head">
            <h2 className="ov-section-heading">
              {isZh ? "活跃与存储" : "Activity & Storage"}
            </h2>
            <div
              className="pop-heatmap-modes ov-pulse-modes"
              role="tablist"
              aria-label={isZh ? "活跃维度切换" : "Activity view switcher"}
            >
              {ACTIVITY_TABS.map((tabId, idx) => {
                const active = activityTab === tabId;
                const label =
                  tabId === "daily"
                    ? tr.popover.heatmapDaily
                    : tabId === "weekly"
                      ? tr.popover.heatmapWeekly
                      : tabId === "cumulative"
                        ? tr.popover.heatmapCumulative
                        : isZh
                          ? "柱状"
                          : "24d";
                return (
                  <button
                    key={tabId}
                    ref={(el) => {
                      activityTabRefs.current[idx] = el;
                    }}
                    type="button"
                    role="tab"
                    aria-selected={active}
                    tabIndex={active ? 0 : -1}
                    className={`pop-mode-pill ov-pulse-mode-pill ${active ? "active" : ""}`}
                    onClick={() => handleSelectActivityTab(tabId)}
                    onKeyDown={(ev) => handleActivityTabKeyDown(ev, idx)}
                  >
                    {label}
                  </button>
                );
              })}
            </div>
          </div>

          <div className="ov-pulse-card">
            <div className="ov-pulse-activity">
              {activityTab === "bars" ? (
                <ActivityHistogram
                  className="ov-histogram"
                  days={effectiveHeatmap.days}
                  last30dTurns={effectiveHeatmap.last30dTurns}
                  todayTurns={effectiveHeatmap.todayTurns}
                  tr={tr}
                  barCount={24}
                  barMaxHeight={72}
                  minBarHeight={7}
                  zeroBarHeight={4}
                />
              ) : (
                <div className="ov-pulse-heatmap-wrap">
                  <ActivityHeatmap
                    className="ov-heatmap"
                    days={effectiveHeatmap.days}
                    mode={heatmapMode}
                    onModeChange={(m) => handleSelectActivityTab(m)}
                    locale={locale}
                    tr={tr}
                    hideHeader
                    hideMonths
                  />
                  <div className="ov-pulse-summary tabular">
                    <span>
                      {isZh
                        ? `近 6 个月 · 累计 ${formatCompactCount(effectiveHeatmap.totalTurns)} 轮对话`
                        : `Last 6 months · ${formatCompactCount(effectiveHeatmap.totalTurns)} total turns`}
                    </span>
                    <span>
                      {isZh
                        ? `今日 ${formatCompactCount(effectiveHeatmap.todayTurns)} 轮`
                        : `Today ${formatCompactCount(effectiveHeatmap.todayTurns)} turns`}
                    </span>
                  </div>
                </div>
              )}
            </div>

            <div className="ov-pulse-storage">
              <div className="ov-storage-head">
                <div className="ov-storage-label">
                  {isZh ? "默认云端存储" : "Default Cloud Storage"}
                </div>
                <div className="ov-storage-provider" title={quotaDisplay.subtitleTooltip}>
                  <span className="ov-storage-provider-icon" aria-hidden="true">
                    {quotaDisplay.providerBadge ? (
                      renderOverviewProviderIcon(quotaDisplay.providerBadge.icon, 16)
                    ) : (
                      <HumaBirdMark size={15} />
                    )}
                  </span>
                  <span className="ov-storage-provider-name truncate">{storageProviderName}</span>
                </div>
              </div>

              <div className="ov-storage-meter">
                <div className="ov-storage-readout tabular">
                  <span className="ov-storage-used truncate">{storageUsedText}</span>
                  {storageCapText && (
                    <span className="ov-storage-cap truncate">{storageCapText}</span>
                  )}
                </div>
                <div className="ov-storage-track" aria-hidden="true">
                  <span
                    className={`ov-storage-fill tone-${storageBarTone}`}
                    style={{ width: `${storageBarPct}%` }}
                  />
                </div>
              </div>

              <button
                type="button"
                className="ov-storage-link chrome"
                onClick={onNavigateRemotes}
              >
                {defaultRemote
                  ? isZh
                    ? "管理上游与加密 →"
                    : "Manage storage & E2EE →"
                  : isZh
                    ? "挂载云端上游 →"
                    : "Mount cloud remote →"}
              </button>
            </div>
          </div>
        </section>
      </div>
    </div>
  );
}
