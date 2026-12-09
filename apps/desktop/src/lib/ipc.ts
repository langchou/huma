import type { UnlistenFn } from "@tauri-apps/api/event";
import { createDemoStore, type DemoStore } from "./demo-data.ts";
import { buildGdriveRemoteUrl } from "./gdrive.ts";
import {
  __resetQuotaCacheForTests,
  CLOUDFLARE_R2_FREE_CLASS_A_OPS,
  CLOUDFLARE_R2_FREE_CLASS_B_OPS,
  CLOUDFLARE_R2_FREE_STORAGE_BYTES,
  CLOUDFLARE_R2_SAFE_CAP_BYTES,
  DEFAULT_GDRIVE_FREE_QUOTA_POLICY,
  GOOGLE_DRIVE_FREE_STORAGE_BYTES,
  GOOGLE_DRIVE_SAFE_CAP_BYTES,
  isGdriveRemote,
  isQuotaSupportedRemote,
  isR2Remote,
} from "./quota-helpers.ts";
import type {
  ActivityHeatmapDay,
  ActivityHeatmapReport,
  AppBootstrap,
  AutoMirrorMode,
  AutoMirrorProgressEvent,
  AutoMirrorRunReport,
  AutostartStatus,
  BidirectionalSyncResult,
  BranchInfo,
  CheckoutResult,
  CheckpointResult,
  ClearAutoMirrorReport,
  ClearRemoteCredentialsResult,
  CompactRemoteResult,
  CompleteOnboardingRequest,
  CompleteOnboardingResponse,
  ConfigPatch,
  ConfiguredRemote,
  DaemonLogsResult,
  DaemonPauseResult,
  DaemonStatusReport,
  DaemonStopResult,
  DaemonSyncNowResult,
  DesktopUpdateState,
  DetectHarnessesResult,
  DlpAuditEvent,
  ExportGitLayoutResult,
  GcRemoteResult,
  GitCommitDetail,
  GitLogEntry,
  GitLogResult,
  GitOperationStatusEvent,
  GitRefsResult,
  HarnessType,
  HumaConfig,
  HydrateHeadResult,
  InitHumaResult,
  IpcError,
  LanguagePreference,
  ListSessionsResult,
  LocalCoalesceResult,
  Locale,
  MountCloudflareResult,
  MountGoogleDriveOauthInput,
  MountGoogleDriveOauthResponse,
  NavNavigateEvent,
  OpenPermissionSettingsResponse,
  PermissionPane,
  PermissionsStatusReport,
  ReconcileBranchesResult,
  RemoteFreeTierInfo,
  RemoteKind,
  RemoteProvider,
  RemoteQuotaPolicy,
  RemoteQuotaReport,
  RemoteRotateResult,
  RemotesListResult,
  ResetOnboardingResponse,
  SearchSessionsResult,
  SemanticDiffResult,
  SessionDetail,
  SessionHeadSummary,
  SetupAntigravitySkillResult,
  SnapshotResult,
  StatusReport,
  StorageSyncResult,
  SyncPulledEvent,
  SynthesizeHeadsResult,
  TailscaleConnectRequest,
  TailscalePeerSyncProgress,
  TailscaleSettingsPatch,
  TailscaleStatusReport,
  TailscaleSyncPeersResult,
  ThemePreference,
  ToolAvailability,
  UninstallExecuteResponse,
  UninstallOptions,
  UninstallPlanItem,
  UninstallPreviewResponse,
  UpsertRemoteRequest,
  V1MigrationReport,
  V1MigrationStatus,
  VerifyRemoteResult,
} from "./types.ts";

declare global {
  interface Window {
    __TAURI_INTERNALS__?: unknown;
    __TAURI__?: unknown;
  }
}

export function isTauriRuntime(): boolean {
  if (typeof window === "undefined") return false;
  return Boolean(window.__TAURI_INTERNALS__ || window.__TAURI__);
}

// Matches CSI (\x1b[... or 8-bit \u009b...), OSC (\x1b]...BEL/ST), and 2-byte ESC sequences
const ANSI_ESCAPE_RE =
  // eslint-disable-next-line no-control-regex
  /(?:\x1b\[[0-9;?]*[ -/]*[@-~]|\u009b[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b[@-Z\\-_])/g;

/**
 * Defensively strips ANSI terminal escape sequences (CSI colors, OSC links, cursor codes)
 * so GUI toasts and inline notices never surface raw `[31m` terminal artifacts.
 */
export function stripAnsi(text: string): string {
  if (!text) return "";
  return text.replace(ANSI_ESCAPE_RE, "");
}

function normalizeErrorForDedup(text: string): string {
  return text.replace(/\s+/g, " ").trim().toLowerCase();
}

function deduplicateInlineParenthetical(text: string): string {
  const match = text.match(/^(.+?)\s*\((.+)\)$/s);
  if (!match) return text;
  const head = match[1].trim();
  const tail = match[2].trim();
  const normHead = normalizeErrorForDedup(head);
  const normTail = normalizeErrorForDedup(tail);
  if (!normHead || !normTail) return text;
  if (normHead === normTail || normHead.includes(normTail)) return head;
  if (normTail.includes(normHead)) return tail;
  return text;
}

export function formatIpcError(err: unknown): string {
  if (!err) return "Unknown error";
  if (typeof err === "string") {
    const clean = stripAnsi(err).trim();
    return clean ? deduplicateInlineParenthetical(clean) : "Unknown error";
  }
  if (typeof err === "object") {
    const e = err as Partial<IpcError> & { message?: string };
    const cleanMessage = typeof e.message === "string" ? stripAnsi(e.message).trim() : "";
    const cleanDetail = typeof e.detail === "string" ? stripAnsi(e.detail).trim() : "";
    if (cleanMessage && cleanDetail) {
      const normMsg = normalizeErrorForDedup(cleanMessage);
      const normDet = normalizeErrorForDedup(cleanDetail);
      if (normMsg === normDet || normMsg.includes(normDet)) {
        return deduplicateInlineParenthetical(cleanMessage);
      }
      if (normDet.includes(normMsg)) {
        return deduplicateInlineParenthetical(cleanDetail);
      }
      return `${cleanMessage} (${cleanDetail})`;
    }
    if (cleanMessage) return deduplicateInlineParenthetical(cleanMessage);
    if (cleanDetail) return deduplicateInlineParenthetical(cleanDetail);
  }
  const fallback = stripAnsi(String(err)).trim();
  return fallback ? deduplicateInlineParenthetical(fallback) : "Unknown error";
}

// =============================================================================
// Browser Preview Fallback Bus (when running `vite dev` outside Tauri)
// =============================================================================

type EventName =
  | "daemon:state-changed"
  | "update:state-changed"
  | "git:operation-status"
  | "nav:navigate"
  | "huma:navigate"
  | "popover:shown"
  | "harnesses:changed"
  | "sessions:updated"
  | "quota:invalidated"
  | "sync:pulled"
  | "auto-mirror:progress"
  | "auto-mirror:updated"
  | "auto-mirror:reconciled"
  | "tailscale:state-changed"
  | "tailscale:sync-progress";

export interface OpenMainWindowOptions {
  tab?: string;
  openUpdateModal?: boolean;
}

export interface QuotaInvalidatedEvent {
  remoteName?: string | null;
  uploadedAt?: string | null;
}

type EventPayloadMap = {
  "daemon:state-changed": DaemonStatusReport;
  "update:state-changed": DesktopUpdateState;
  "git:operation-status": GitOperationStatusEvent;
  "nav:navigate": NavNavigateEvent;
  "huma:navigate": NavNavigateEvent;
  "popover:shown": unknown;
  "harnesses:changed": unknown;
  "sessions:updated": unknown;
  "quota:invalidated": QuotaInvalidatedEvent | null | undefined;
  "sync:pulled": SyncPulledEvent;
  "auto-mirror:progress": AutoMirrorProgressEvent;
  "auto-mirror:updated": unknown;
  "auto-mirror:reconciled": unknown;
  "tailscale:state-changed": TailscaleStatusReport;
  "tailscale:sync-progress": TailscalePeerSyncProgress;
};

let demoTailscaleState: TailscaleStatusReport = {
  sidecarAvailable: true,
  sidecarPath: "/Applications/Huma.app/Contents/MacOS/huma-tsnet",
  backendState: "Stopped",
  authUrl: null,
  lastError: null,
  settings: {
    enabled: false,
    autoConnect: true,
    autoSync: true,
    allowPeerInbound: true,
    tunnelPrivateRemotes: true,
    hostname: "huma-macbook-pro",
    controlUrl: "",
    meshPort: 24862,
  },
  hasSavedAuthKey: false,
  health: [],
  selfNode: null,
  peers: [],
  lastSyncAt: null,
  syncingPeerId: null,
};

let demoStoreInstance: DemoStore | null = null;
let demoDownloadTimer: ReturnType<typeof setInterval> | null = null;
let demoPopoverPinned = false;
const demoListeners = new Map<string, Set<(payload: unknown) => void>>();

function getDemoStore(): DemoStore {
  if (!demoStoreInstance) {
    demoStoreInstance = createDemoStore();
  }
  return demoStoreInstance;
}

/**
 * Reset the in-memory browser-preview demo store, active timers, and event listeners
 * so unit tests always run against fresh defaults regardless of file execution order.
 */
export function __resetDemoStateForTests(): void {
  if (demoDownloadTimer) {
    clearInterval(demoDownloadTimer);
    demoDownloadTimer = null;
  }
  demoListeners.clear();
  demoStoreInstance = null;
  demoPopoverPinned = false;
  __resetQuotaCacheForTests();
}

function hashDemoSeed(input: string): number {
  let h = 2166136261 >>> 0;
  for (let i = 0; i < input.length; i += 1) {
    h ^= input.charCodeAt(i);
    h = Math.imul(h, 16777619) >>> 0;
  }
  return h >>> 0;
}

function formatDemoLocalDate(date: Date): string {
  const y = date.getFullYear();
  const m = String(date.getMonth() + 1).padStart(2, "0");
  const d = String(date.getDate()).padStart(2, "0");
  return `${y}-${m}-${d}`;
}

function buildDemoActivityHeatmap(
  rawHarness: string | null,
  rawDays: number,
): ActivityHeatmapReport {
  const harness = rawHarness && rawHarness.trim() ? rawHarness.trim() : null;
  const totalDays = Math.max(1, Math.min(366, Math.round(Number.isFinite(rawDays) ? rawDays : 182)));

  const scaleByHarness: Record<string, number> = {
    all: 1.0,
    antigravity: 0.42,
    "claude-code": 0.36,
    codex: 0.28,
    opencode: 0.22,
    cursor: 0.2,
    pi: 0.16,
    "gemini-cli": 0.18,
  };
  const scale = harness ? (scaleByHarness[harness] ?? 0.2) : 1.0;

  let seed = hashDemoSeed(`huma-heatmap:${harness ?? "all"}`);
  const nextRand = () => {
    seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
    return seed / 4294967296;
  };

  const today = new Date();
  const baseYear = today.getFullYear();
  const baseMonth = today.getMonth();
  const baseDay = today.getDate();

  const days: ActivityHeatmapDay[] = [];
  for (let offset = totalDays - 1; offset >= 0; offset -= 1) {
    const dt = new Date(baseYear, baseMonth, baseDay - offset, 12, 0, 0, 0);
    const dow = dt.getDay(); // 0=Sun..6=Sat
    const isWeekend = dow === 0 || dow === 6;
    const recencyBoost = 0.55 + 0.65 * ((totalDays - 1 - offset) / Math.max(1, totalDays - 1));
    const wave = 0.65 + 0.45 * Math.sin((totalDays - offset) * 0.27 + (scale * 7));
    const r1 = nextRand();
    const r2 = nextRand();

    // Occasional quiet rest days, more frequent on weekends, never empty on today
    const quietChance = offset === 0 ? 0 : isWeekend ? 0.42 : 0.14;
    if (r1 < quietChance) {
      days.push({
        date: formatDemoLocalDate(dt),
        sessions: 0,
        turns: 0,
        bytes: 0,
      });
      continue;
    }

    // Occasional intense sprint spikes for high-contrast peak heatmap squares
    const spike = r2 > 0.91 ? 2.15 : r2 > 0.78 ? 1.45 : 1.0;
    const weekdayFactor = isWeekend ? 0.52 : 1.0;
    const rawTurns = Math.round(
      (36 + r1 * 210) * scale * recencyBoost * wave * weekdayFactor * spike,
    );
    const turns = offset === 0 ? Math.max(18, rawTurns) : Math.max(4, rawTurns);
    const sessions = Math.max(1, Math.round(turns / (14 + r2 * 14)));
    const bytes = turns * Math.round(4_200 + r1 * 3_800);

    days.push({
      date: formatDemoLocalDate(dt),
      sessions,
      turns,
      bytes,
    });
  }

  const todayEntry = days[days.length - 1] ?? { date: formatDemoLocalDate(today), sessions: 0, turns: 0, bytes: 0 };
  const last30 = days.slice(-30);
  let last30dSessions = 0;
  let last30dTurns = 0;
  let activeDays30d = 0;
  for (const d of last30) {
    last30dSessions += d.sessions;
    last30dTurns += d.turns;
    if (d.turns > 0 || d.sessions > 0) activeDays30d += 1;
  }

  let totalSessions = 0;
  let totalTurns = 0;
  let peakDailyTurns = 0;
  for (const d of days) {
    totalSessions += d.sessions;
    totalTurns += d.turns;
    if (d.turns > peakDailyTurns) peakDailyTurns = d.turns;
  }

  return {
    harness,
    days,
    todaySessions: todayEntry.sessions,
    todayTurns: todayEntry.turns,
    last30dSessions,
    last30dTurns,
    totalSessions,
    totalTurns,
    activeDays30d,
    peakDailyTurns,
  };
}

function emitDemoEvent<K extends EventName>(event: K, payload: EventPayloadMap[K]): void {
  const listeners = demoListeners.get(event);
  if (!listeners) return;
  for (const fn of listeners) {
    fn(structuredClone(payload));
  }
}

function clone<T>(val: T): T {
  return structuredClone(val);
}

function providerToKind(provider: RemoteProvider): RemoteKind {
  if (provider === "cf-r2") return "cf-r2";
  if (provider === "gdrive") return "gdrive";
  if (provider === "r2" || provider === "s3") return "s3";
  if (provider === "oss") return "oss";
  if (provider === "webdav") return "webdav";
  if (provider === "local-folder") return "local";
  if (provider === "rclone") return "rclone";
  return "git";
}

function randomShortHex(): string {
  return Math.random().toString(16).slice(2, 9).padEnd(7, "a");
}

async function runDemoCommand<T>(cmd: string, args: Record<string, unknown> = {}): Promise<T> {
  const s = getDemoStore();

  switch (cmd) {
    case "get_app_bootstrap":
      return clone(s.bootstrap) as T;

    case "init_huma": {
      s.bootstrap.initialized = true;
      if (typeof args.deviceName === "string" && args.deviceName.trim()) {
        s.config.deviceName = args.deviceName.trim();
      }
      if (typeof args.defaultBranch === "string" && args.defaultBranch.trim()) {
        s.config.defaultBranch = args.defaultBranch.trim();
      }
      return clone({
        alreadyInitialized: false,
        config: s.config,
        headCommit: s.status.headCommit,
      } satisfies InitHumaResult) as T;
    }

    case "get_status":
      return clone(s.status) as T;

    case "get_config":
      return clone(s.config) as T;

    case "update_config": {
      const patch = (args.patch ?? {}) as ConfigPatch;
      if (patch.deviceName !== undefined) s.config.deviceName = patch.deviceName;
      if (patch.defaultBranch !== undefined) s.config.defaultBranch = patch.defaultBranch;
      if (patch.autoSync !== undefined) s.config.autoSync = patch.autoSync;
      if (patch.defaultRemote !== undefined) s.config.defaultRemote = patch.defaultRemote;
      if (patch.closeToTray !== undefined) s.config.closeToTray = patch.closeToTray;
      if (patch.idleSeconds !== undefined) {
        s.config.idleSeconds = patch.idleSeconds;
        if (s.daemon.state) s.daemon.state.idleSeconds = patch.idleSeconds;
      }
      if (patch.intervalSeconds !== undefined) {
        s.config.intervalSeconds = patch.intervalSeconds;
        if (s.daemon.state) s.daemon.state.intervalMs = patch.intervalSeconds * 1000;
      }
      if (patch.resourceProfile !== undefined) {
        s.config.resourceProfile = patch.resourceProfile;
      }
      if (patch.update) {
        s.config.update = { ...(s.config.update ?? {}), ...patch.update };
      }
      s.config.updatedAt = new Date().toISOString();
      return clone(s.config) as T;
    }

    case "set_language": {
      const pref = args.locale as LanguagePreference;
      const resolved: Locale = pref === "auto" ? "zh-CN" : pref;
      const saved: Locale | null = pref === "auto" ? null : pref;
      s.bootstrap.locale = resolved;
      s.bootstrap.savedLanguage = saved;
      s.config.language = saved ?? undefined;
      return { locale: resolved, savedLanguage: saved } as T;
    }

    case "detect_harnesses":
      return clone({ harnesses: s.harnesses } satisfies DetectHarnessesResult) as T;

    case "set_harness_enabled": {
      const harness = args.harness as HarnessType;
      const enabled = Boolean(args.enabled);
      const found = s.harnesses.find((h) => h.harness === harness);
      if (found) found.enabled = enabled;
      if (s.config.harnesses[harness]) {
        s.config.harnesses[harness]!.enabled = enabled;
      }
      if (s.status.detectedHarnesses[harness]) {
        s.status.detectedHarnesses[harness].enabled = enabled;
      }
      emitDemoEvent("harnesses:changed", null);
      return clone(s.config) as T;
    }

    case "set_harness_auto_mirror_mode": {
      const harness = args.harness as HarnessType;
      const rawMode = String(args.mode ?? "same-harness") as AutoMirrorMode;
      const found = s.harnesses.find((h) => h.harness === harness);
      const requiresNativeBinary = harness === "antigravity" || harness === "agy-cli";
      const supportsCrossAgent =
        typeof found?.supportsCrossAgentMirror === "boolean"
          ? found.supportsCrossAgentMirror
          : false;
      const supportsNative =
        typeof found?.supportsNativeAutoMirror === "boolean"
          ? found.supportsNativeAutoMirror
          : supportsCrossAgent || requiresNativeBinary;

      let resolvedMode: AutoMirrorMode = "off";
      if (supportsNative) {
        if (rawMode === "off") {
          resolvedMode = "off";
        } else if (rawMode === "cross-agent") {
          resolvedMode = supportsCrossAgent ? "cross-agent" : "same-harness";
        } else {
          resolvedMode = "same-harness";
        }
      }
      const autoMirror = resolvedMode !== "off";

      if (found) {
        found.autoMirrorMode = resolvedMode;
        found.autoMirror = autoMirror;
      }
      if (s.config.harnesses[harness]) {
        s.config.harnesses[harness]!.autoMirrorMode = resolvedMode;
        s.config.harnesses[harness]!.autoMirror = autoMirror;
      } else if (found) {
        s.config.harnesses[harness] = {
          detected: found.detected,
          enabled: found.enabled,
          autoMirror,
          autoMirrorMode: resolvedMode,
          dataDir: found.dataDir,
        };
      }
      if (s.status.detectedHarnesses[harness]) {
        s.status.detectedHarnesses[harness].autoMirrorMode = resolvedMode;
        s.status.detectedHarnesses[harness].autoMirror = autoMirror;
      }
      s.config.updatedAt = new Date().toISOString();
      emitDemoEvent("harnesses:changed", null);
      emitDemoEvent("auto-mirror:updated", { harness, mode: resolvedMode });
      return clone(s.config) as T;
    }

    case "set_harness_auto_mirror": {
      const harness = args.harness as HarnessType;
      const autoMirror = Boolean(args.autoMirror);
      const found = s.harnesses.find((h) => h.harness === harness);
      const requiresNativeBinary = harness === "antigravity" || harness === "agy-cli";
      const supportsCrossAgent =
        typeof found?.supportsCrossAgentMirror === "boolean"
          ? found.supportsCrossAgentMirror
          : false;
      const supportsNative =
        typeof found?.supportsNativeAutoMirror === "boolean"
          ? found.supportsNativeAutoMirror
          : supportsCrossAgent || requiresNativeBinary;
      const resolvedMode: AutoMirrorMode = !autoMirror || !supportsNative
        ? "off"
        : supportsCrossAgent
          ? "cross-agent"
          : "same-harness";
      const effectiveAutoMirror = resolvedMode !== "off";
      if (found) {
        found.autoMirror = effectiveAutoMirror;
        found.autoMirrorMode = resolvedMode;
      }
      if (s.config.harnesses[harness]) {
        s.config.harnesses[harness]!.autoMirror = effectiveAutoMirror;
        s.config.harnesses[harness]!.autoMirrorMode = resolvedMode;
      } else if (found) {
        s.config.harnesses[harness] = {
          detected: found.detected,
          enabled: found.enabled,
          autoMirror: effectiveAutoMirror,
          autoMirrorMode: resolvedMode,
          dataDir: found.dataDir,
        };
      }
      if (s.status.detectedHarnesses[harness]) {
        s.status.detectedHarnesses[harness].autoMirror = effectiveAutoMirror;
        s.status.detectedHarnesses[harness].autoMirrorMode = resolvedMode;
      }
      s.config.updatedAt = new Date().toISOString();
      emitDemoEvent("harnesses:changed", null);
      emitDemoEvent("auto-mirror:updated", { harness, mode: resolvedMode });
      return clone(s.config) as T;
    }

    case "run_auto_mirror_now": {
      const requestedHarness =
        typeof args.harness === "string" && args.harness.trim()
          ? (args.harness.trim() as HarnessType)
          : null;
      const targets = requestedHarness
        ? s.harnesses.filter((h) => h.harness === requestedHarness && h.enabled)
        : s.harnesses.filter((h) => h.enabled && (h.autoMirrorMode ?? (h.autoMirror ? "same-harness" : "off")) !== "off");

      let mirroredCount = 0;
      let skippedCount = 0;
      let pendingAntigravityRestart = false;
      const byHarness: Record<string, number> = {};

      for (const target of targets) {
        const requiresNativeBinaryMirror =
          target.harness === "antigravity" || target.harness === "agy-cli";
        const supportsCrossAgent =
          typeof target.supportsCrossAgentMirror === "boolean"
            ? target.supportsCrossAgentMirror
            : !requiresNativeBinaryMirror;
        const supportsNative =
          typeof target.supportsNativeAutoMirror === "boolean"
            ? target.supportsNativeAutoMirror
            : supportsCrossAgent || requiresNativeBinaryMirror;

        const mode: AutoMirrorMode = !supportsNative
          ? "off"
          : target.autoMirrorMode ??
            (target.autoMirror ? (supportsCrossAgent ? "cross-agent" : "same-harness") : "off");

        if (mode === "off") {
          if (!supportsNative) {
            const sameHarnessCount = s.sessionsData.sessions.filter(
              (sess) => sess.meta.sourceHarness === target.harness,
            ).length;
            skippedCount += sameHarnessCount;
          }
          continue;
        }

        const currentMirrored = target.mirroredSessionsCount ?? 0;
        const eligibleTotal =
          mode === "cross-agent" && supportsCrossAgent
            ? Math.max(
                4,
                s.sessionsData.sessions.filter(
                  (sess) => sess.meta.sourceHarness !== target.harness,
                ).length + 2,
              )
            : 2;

        const newlyMirrored = Math.max(0, eligibleTotal - currentMirrored);
        if (newlyMirrored > 0) {
          emitDemoEvent("auto-mirror:progress", {
            harness: target.harness,
            completed: 0,
            total: newlyMirrored,
            mirrored: 0,
            active: true,
          });
          target.mirroredSessionsCount = currentMirrored + newlyMirrored;
          mirroredCount += newlyMirrored;
          byHarness[target.harness] = newlyMirrored;
          if (target.harness === "antigravity") {
            target.pendingAntigravityRestart = true;
            pendingAntigravityRestart = true;
          }
          emitDemoEvent("auto-mirror:progress", {
            harness: target.harness,
            completed: newlyMirrored,
            total: newlyMirrored,
            mirrored: newlyMirrored,
            active: false,
          });
        } else if (currentMirrored > 0) {
          skippedCount += currentMirrored;
        }
      }

      if (mirroredCount > 0) {
        const nowIso = new Date().toISOString();
        s.daemonLogs.push(
          `${nowIso.slice(0, 19)}Z [auto-mirror] mirrored=${mirroredCount} skipped=${skippedCount} failed=0`,
        );
        emitDemoEvent("harnesses:changed", null);
        emitDemoEvent("auto-mirror:updated", { mirroredCount, pendingAntigravityRestart });
        emitDemoEvent("sessions:updated", null);
      }

      return clone({
        mirroredCount,
        skippedCount,
        failedCount: 0,
        byHarness,
        pendingAntigravityRestart,
      } satisfies AutoMirrorRunReport) as T;
    }

    case "clear_harness_auto_mirrors": {
      const harness = args.harness as HarnessType;
      const found = s.harnesses.find((h) => h.harness === harness);
      const currentMirrored = Math.max(0, found?.mirroredSessionsCount ?? 0);
      const removedCount = currentMirrored;
      const freedBytes = removedCount > 0 ? removedCount * 1_648_200 : 0;

      if (found && removedCount > 0) {
        found.mirroredSessionsCount = 0;
        if (harness === "antigravity") {
          found.pendingAntigravityRestart = false;
        }
        const nowIso = new Date().toISOString();
        s.daemonLogs.push(
          `${nowIso.slice(0, 19)}Z [auto-mirror] cleared harness=${harness} removed=${removedCount} keptModified=0 freedBytes=${freedBytes}`,
        );
        emitDemoEvent("harnesses:changed", null);
        emitDemoEvent("sessions:updated", null);
      }

      return clone({
        harness,
        removedCount,
        keptModifiedCount: 0,
        freedBytes,
        antigravityRunning: false,
      } satisfies ClearAutoMirrorReport) as T;
    }

    case "setup_antigravity_skill": {
      const uninstall = Boolean(args.uninstall);
      s.skillInstalled = !uninstall;
      return {
        action: uninstall ? "uninstalled" : "installed",
        skillPath: "~/.gemini/config/skills/huma",
      } satisfies SetupAntigravitySkillResult as T;
    }

    case "get_daemon_status":
      return clone(s.daemon) as T;

    case "daemon_start": {
      s.daemon.running = true;
      s.daemon.pid = 48291;
      if (s.daemon.state) {
        s.daemon.state.status = "running";
        s.daemon.state.paused = false;
        s.daemon.state.phase = "idle";
      }
      emitDemoEvent("daemon:state-changed", s.daemon);
      return clone(s.daemon) as T;
    }

    case "daemon_stop": {
      const wasRunning = s.daemon.running;
      s.daemon.running = false;
      s.daemon.pid = null;
      if (s.daemon.state) {
        s.daemon.state.status = "stopped";
        s.daemon.state.paused = false;
        s.daemon.state.phase = "idle";
      }
      emitDemoEvent("daemon:state-changed", s.daemon);
      return { stopped: true, wasRunning, pid: null } satisfies DaemonStopResult as T;
    }

    case "daemon_pause": {
      if (s.daemon.state) {
        s.daemon.state.paused = true;
        s.daemon.state.phase = "paused";
      }
      emitDemoEvent("daemon:state-changed", s.daemon);
      return clone({
        running: s.daemon.running,
        pid: s.daemon.pid,
        paused: true,
        state: s.daemon.state,
      } satisfies DaemonPauseResult) as T;
    }

    case "daemon_resume": {
      if (s.daemon.state) {
        s.daemon.state.paused = false;
        s.daemon.state.phase = "idle";
      }
      emitDemoEvent("daemon:state-changed", s.daemon);
      return clone({
        running: s.daemon.running,
        pid: s.daemon.pid,
        paused: false,
        state: s.daemon.state,
      } satisfies DaemonPauseResult) as T;
    }

    case "daemon_sync_now": {
      const targetRemote =
        (typeof args.remoteName === "string" && args.remoteName.trim()) ||
        s.config.defaultRemote ||
        s.remotes[0]?.name ||
        "origin";
      emitDemoEvent("git:operation-status", { op: "sync", running: true });
      if (s.daemon.state) {
        s.daemon.running = true;
        s.daemon.state.status = "running";
        s.daemon.state.paused = false;
        s.daemon.state.phase = "pulling";
        s.daemon.state.lastError = null;
        s.daemon.state.activeRemote = targetRemote;
        s.daemon.state.uploadProgress = null;
        s.daemon.state.pullProgress = {
          remoteName: targetRemote,
          stage: "downloading-packs",
          completedWaves: 1,
          totalWaves: 2,
          completedObjects: 16,
          totalObjects: 32,
          downloadedBytes: 8_400_000,
          totalBytes: 16_800_000,
          pulledEvents: 6,
          pulledSessions: 1,
          pulledTurns: 12,
          remoteDevices: s.daemon.state.remoteDevicesCount ?? 2,
        };
      }
      emitDemoEvent("daemon:state-changed", s.daemon);
      emitDemoEvent("sync:pulled", {
        remoteName: targetRemote,
        pulledSessions: 1,
        pulledTurns: 12,
        completedWaves: 1,
        totalWaves: 2,
      });
      await new Promise((r) => setTimeout(r, 120));
      if (s.daemon.state) {
        s.daemon.state.pullProgress = null;
        s.daemon.state.lastPullAt = new Date().toISOString();
        s.daemon.state.lastPullSessions = 1;
        s.daemon.state.lastPullTurns = 12;
        s.daemon.state.phase = "uploading";
        s.daemon.state.uploadProgress = {
          remoteName: targetRemote,
          stage: "uploading",
          completedObjects: 42,
          totalObjects: 180,
          completedBytes: 14_200_000,
          totalBytes: 68_500_000,
          completedEvents: 12,
          totalEvents: 48,
          waveIndex: 2,
          totalWaves: 8,
          detail: null,
        };
      }
      emitDemoEvent("daemon:state-changed", s.daemon);
      await new Promise((r) => setTimeout(r, 150));
      if (s.daemon.state) {
        s.daemon.state.uploadProgress = {
          remoteName: targetRemote,
          stage: "committing",
          completedObjects: 180,
          totalObjects: 180,
          completedBytes: 68_500_000,
          totalBytes: 68_500_000,
          completedEvents: 48,
          totalEvents: 48,
          waveIndex: 8,
          totalWaves: 8,
          detail: null,
        };
      }
      emitDemoEvent("daemon:state-changed", s.daemon);
      await new Promise((r) => setTimeout(r, 150));
      const nowIso = new Date().toISOString();
      if (s.daemon.state) {
        s.daemon.state.phase = "idle";
        s.daemon.state.pendingUpload = false;
        s.daemon.state.pendingUploadCommits = 0;
        s.daemon.state.pendingUploadSessions = 0;
        s.daemon.state.lastUploadAt = nowIso;
        s.daemon.state.lastPullAt = nowIso;
        s.daemon.state.totalSyncs += 1;
        s.daemon.state.uploadProgress = null;
        s.daemon.state.pullProgress = null;
        s.daemon.state.activeRemote = null;
      }
      for (const live of s.sessionsData.liveSessions) {
        if (live.syncState === "modified") live.syncState = "synced";
      }
      s.daemonLogs.push(
        `${nowIso.slice(0, 19)}Z [sync] manual bidirectional sync completed cleanly <-> ${targetRemote}`,
      );
      emitDemoEvent("daemon:state-changed", s.daemon);
      emitDemoEvent("quota:invalidated", { remoteName: targetRemote, uploadedAt: nowIso });
      emitDemoEvent("git:operation-status", { op: "sync", running: false });
      return clone({
        mode: "daemon",
        triggered: true,
        completed: true,
        alreadyInProgress: false,
        pid: s.daemon.pid,
        summary: s.daemon.state?.lastSync ?? null,
        state: s.daemon.state,
      } satisfies DaemonSyncNowResult) as T;
    }

    case "get_daemon_logs": {
      const tail = typeof args.tailLines === "number" ? args.tailLines : 200;
      return {
        logPath: s.daemon.logPath,
        lines: s.daemonLogs.slice(-tail),
      } satisfies DaemonLogsResult as T;
    }

    case "get_autostart_status":
      return clone(s.autostart) as T;

    case "set_app_autostart": {
      s.autostart.appAutostartEnabled = Boolean(args.enabled);
      return { enabled: s.autostart.appAutostartEnabled } as T;
    }

    case "list_sessions":
      return clone(s.sessionsData) as T;

    case "get_session_detail": {
      const fp = String(args.projectFingerprint ?? "");
      const slug = String(args.sessionSlug ?? "");
      const requestedHeadId = typeof args.headId === "string" && args.headId.trim() ? args.headId.trim() : null;
      const key = `${fp}/${slug}`;
      const existing = s.sessionDetails[key];
      if (existing) {
        const out = clone(existing);
        if (requestedHeadId && out.heads?.some((h) => h.headId === requestedHeadId)) {
          out.activeHeadId = requestedHeadId;
          const activeHead = out.heads.find((h) => h.headId === requestedHeadId)!;
          // Reflect head-specific hydration / redaction state on native mirror artifacts in demo preview
          out.artifacts = out.artifacts.map((art) =>
            art.isNativeMirror
              ? {
                  ...art,
                  hydrated: activeHead.nativeMirrorHydrated,
                  dlpRedacted: activeHead.nativeMirrorRedacted,
                  dlpStatus: activeHead.nativeMirrorRedacted ? "stripped_by_policy" : "clean",
                }
              : art,
          );
          if (requestedHeadId !== existing.heads?.[0]?.headId) {
            out.turns = [
              ...out.turns.slice(0, 1),
              {
                id: `turn-${requestedHeadId}-1`,
                sequence: Math.max(1, activeHead.turnCount - 1),
                role: "user",
                sourceHarness: activeHead.harness,
                sourceDevice: activeHead.ownerDeviceId,
                createdAt: activeHead.lastTurnAt || activeHead.updatedAt,
                content:
                  activeHead.forkReason ||
                  `Continued session on ${activeHead.ownerDeviceId} via ${activeHead.harness}.`,
              },
              {
                id: `turn-${requestedHeadId}-2`,
                sequence: activeHead.turnCount,
                role: "assistant",
                sourceHarness: activeHead.harness,
                sourceDevice: activeHead.ownerDeviceId,
                createdAt: activeHead.updatedAt,
                content: activeHead.nativeMirrorRedacted
                  ? "Completed parallel branch updates. [REDACTED:AWS_SECRET_ACCESS_KEY:9f2a10c4] Binary mirror stripped per DLP policy."
                  : `Fork head ${activeHead.headId} synced via Per-Writer WAL (${activeHead.turnCount} turns, zero merge conflicts).`,
              },
            ];
          }
        }
        return out as T;
      }
      const match = s.sessionsData.sessions.find(
        (sess) => sess.projectFingerprint === fp && sess.meta.slug === slug,
      );
      if (match) {
        return clone({
          projectFingerprint: fp,
          sessionId: match.sessionId,
          activeHeadId: requestedHeadId ?? match.heads?.[0]?.headId,
          heads: match.heads,
          dlpAuditEvents: match.sessionId
            ? s.dlpAuditEvents.filter((e) => e.sessionId === match.sessionId)
            : [],
          meta: match.meta,
          turns: [],
          artifacts: [],
          context: "",
          merges: [],
          commits: [],
        } satisfies SessionDetail) as T;
      }
      throw { code: "NOT_FOUND", message: `Session not found: ${key}` };
    }

    case "hydrate_head": {
      const sessionId = String(args.sessionId ?? "");
      const headId = String(args.headId ?? "");
      let foundHead: SessionHeadSummary | null = null;

      for (const detail of Object.values(s.sessionDetails)) {
        if (detail.sessionId === sessionId || !sessionId) {
          const h = detail.heads?.find((x) => x.headId === headId);
          if (h) {
            h.nativeMirrorHydrated = true;
            foundHead = h;
          }
        }
      }
      for (const sess of s.sessionsData.sessions) {
        if (sess.sessionId === sessionId || !sessionId) {
          const h = sess.heads?.find((x) => x.headId === headId);
          if (h) {
            h.nativeMirrorHydrated = true;
            foundHead = h;
          }
          if (sess.heads) {
            sess.hasUnhydratedMirror = sess.heads.some(
              (x) => x.hasNativeMirror && !x.nativeMirrorHydrated && !x.nativeMirrorRedacted,
            );
          }
        }
      }
      if (!foundHead) {
        throw { code: "NOT_FOUND", message: `Session head not found: ${headId}` };
      }
      return {
        sessionId: foundHead.sessionId,
        headId: foundHead.headId,
        chunksDownloaded: 18,
        bytesDownloaded: 2_845_120,
        hydrated: true,
      } satisfies HydrateHeadResult as T;
    }

    case "synthesize_heads": {
      const sessionId = String(args.sessionId ?? "");
      const sourceHeadIds = Array.isArray(args.sourceHeadIds)
        ? args.sourceHeadIds.map(String)
        : [];
      if (sourceHeadIds.length < 2) {
        throw {
          code: "INVALID_INPUT",
          message: "Select at least two heads to synthesize.",
        };
      }
      const nowIso = new Date().toISOString();
      const shortId = randomShortHex();
      const newHeadId = `head-synth-${shortId}`;
      const turnHash = `turn-synth-${shortId}a1b2c3`;
      const snapshotHash = `snap-synth-${shortId}d4e5f6`;
      const targetHarness = (args.targetHarness as HarnessType | undefined) ?? "antigravity";
      const summaryText =
        typeof args.summary === "string" && args.summary.trim()
          ? args.summary.trim()
          : `Synthesized ${sourceHeadIds.length} concurrent heads (${sourceHeadIds.join(", ")}) into a unified continuation head.`;

      const newHead: SessionHeadSummary = {
        headId: newHeadId,
        sessionId,
        ownerDeviceId: s.config.deviceName,
        harness: targetHarness,
        headSnapshotHash: snapshotHash,
        tipTurnHash: turnHash,
        forkedFromHeadId: sourceHeadIds[0],
        forkReason: `Synthesized ${sourceHeadIds.length} heads`,
        status: "active",
        turnCount: 1,
        artifactCount: 0,
        hasNativeMirror: false,
        nativeMirrorHydrated: true,
        nativeMirrorRedacted: false,
        lastTurnAt: nowIso,
        updatedAt: nowIso,
      };

      for (const detail of Object.values(s.sessionDetails)) {
        if (detail.sessionId === sessionId) {
          detail.heads = detail.heads ?? [];
          for (const h of detail.heads) {
            if (sourceHeadIds.includes(h.headId)) {
              h.status = "synthesized";
            }
          }
          detail.heads.unshift(clone(newHead));
          detail.activeHeadId = newHeadId;
          detail.turns.push({
            id: turnHash,
            sequence: detail.turns.length + 1,
            role: "system",
            type: "checkpoint",
            sourceHarness: targetHarness,
            sourceDevice: s.config.deviceName,
            createdAt: nowIso,
            content: summaryText,
          });
        }
      }
      for (const sess of s.sessionsData.sessions) {
        if (sess.sessionId === sessionId) {
          sess.heads = sess.heads ?? [];
          for (const h of sess.heads) {
            if (sourceHeadIds.includes(h.headId)) {
              h.status = "synthesized";
            }
          }
          sess.heads.unshift(clone(newHead));
          sess.headCount = sess.heads.length;
          sess.turnCount += 1;
          sess.lastTurnAt = nowIso;
        }
      }

      return {
        sessionId,
        newHeadId,
        turnHash,
        snapshotHash,
      } satisfies SynthesizeHeadsResult as T;
    }

    case "search_sessions": {
      const rawQuery = String(args.query ?? "").trim();
      const q = rawQuery.toLowerCase();
      const harnessFilter =
        typeof args.harness === "string" && args.harness ? args.harness : null;
      const projectFilter =
        typeof args.projectFingerprint === "string" && args.projectFingerprint
          ? args.projectFingerprint
          : null;
      const limit = typeof args.limit === "number" ? args.limit : 30;
      if (!q) {
        return {
          query: rawQuery,
          durationMs: 1,
          sessionHits: [],
          turnHits: [],
        } satisfies SearchSessionsResult as T;
      }

      const sessionHits: SearchSessionsResult["sessionHits"] = [];
      const turnHits: SearchSessionsResult["turnHits"] = [];

      for (const sess of s.sessionsData.sessions) {
        if (harnessFilter && sess.meta.sourceHarness !== harnessFilter) continue;
        if (projectFilter && sess.projectFingerprint !== projectFilter) continue;

        const key = `${sess.projectFingerprint}/${sess.meta.slug}`;
        const detail = s.sessionDetails[key];
        const sid = sess.sessionId ?? sess.meta.id;
        const hay = `${sess.meta.title} ${sess.meta.slug} ${sess.projectName} ${detail?.context ?? ""} ${(sess.meta.tags ?? []).join(" ")}`.toLowerCase();

        let matchedTurnSnippet: string | null = null;
        if (detail) {
          for (const turn of detail.turns) {
            if (turn.content.toLowerCase().includes(q)) {
              const idx = turn.content.toLowerCase().indexOf(q);
              const start = Math.max(0, idx - 24);
              const snippet = turn.content.slice(start, start + 120);
              if (!matchedTurnSnippet) matchedTurnSnippet = snippet;
              if (turnHits.length < limit) {
                turnHits.push({
                  turnHash: turn.id,
                  sessionId: sid,
                  role: turn.role,
                  snippet,
                  createdAt: turn.createdAt,
                });
              }
            }
          }
        }

        if (hay.includes(q) || matchedTurnSnippet) {
          if (sessionHits.length < limit) {
            sessionHits.push({
              sessionId: sid,
              projectFingerprint: sess.projectFingerprint,
              title: sess.meta.title,
              displaySlug: sess.meta.slug,
              snippet: matchedTurnSnippet || detail?.context?.slice(0, 120) || sess.meta.title,
            });
          }
        }
      }

      return {
        query: rawQuery,
        durationMs: 2,
        sessionHits,
        turnHits,
      } satisfies SearchSessionsResult as T;
    }

    case "get_dlp_audit": {
      const sessionId =
        typeof args.sessionId === "string" && args.sessionId.trim()
          ? args.sessionId.trim()
          : null;
      const headId =
        typeof args.headId === "string" && args.headId.trim() ? args.headId.trim() : null;
      const limit = typeof args.limit === "number" ? args.limit : 100;
      const filtered = s.dlpAuditEvents.filter((evt) => {
        if (sessionId && evt.sessionId !== sessionId) return false;
        if (headId && evt.headId !== headId) return false;
        return true;
      });
      return clone(filtered.slice(0, limit)) as T;
    }

    case "get_v1_migration_status":
      return clone(s.migrationStatus) as T;

    case "run_v1_migration": {
      const nowIso = new Date().toISOString();
      const report: V1MigrationReport = {
        projectsMigrated: s.sessionsData.projects.length,
        sessionsMigrated: s.sessionsData.sessions.length,
        headsMigrated: s.sessionsData.sessions.reduce(
          (acc, sess) => acc + (sess.headCount ?? sess.heads?.length ?? 1),
          0,
        ),
        turnsMigrated: s.sessionsData.sessions.reduce((acc, sess) => acc + sess.turnCount, 0),
        artifactsMigrated: s.sessionsData.sessions.reduce(
          (acc, sess) => acc + sess.artifactCount,
          0,
        ),
        missingBlobsCount: 0,
        v1Untouched: true,
        migratedAt: nowIso,
      };
      s.migrationStatus.migrated = true;
      s.migrationStatus.report = report;
      s.bootstrap.v2Migrated = true;
      s.bootstrap.migrationPromptNeeded = false;
      return clone(report) as T;
    }

    case "export_git_layout": {
      const outDir = String(args.outDir ?? "/Users/dev/huma-git-export");
      const targetSessionId =
        typeof args.sessionId === "string" && args.sessionId.trim() ? args.sessionId.trim() : null;
      const matchedSessions = targetSessionId
        ? s.sessionsData.sessions.filter(
            (sess) => sess.sessionId === targetSessionId || sess.meta.id === targetSessionId,
          )
        : s.sessionsData.sessions;
      return {
        outDir,
        projectsExported: targetSessionId ? Math.min(1, matchedSessions.length) : s.sessionsData.projects.length,
        sessionsExported: matchedSessions.length,
        headsExported: matchedSessions.reduce(
          (acc, sess) => acc + (sess.headCount ?? sess.heads?.length ?? 1),
          0,
        ),
        turnsExported: matchedSessions.reduce((acc, sess) => acc + sess.turnCount, 0),
        artifactsExported: matchedSessions.reduce((acc, sess) => acc + sess.artifactCount, 0),
        skippedUnhydrated: matchedSessions.filter((sess) => sess.hasUnhydratedMirror).length,
      } satisfies ExportGitLayoutResult as T;
    }

    case "compact_remote": {
      const targetName =
        (typeof args.remoteName === "string" && args.remoteName.trim()) ||
        s.config.defaultRemote ||
        s.remotes[0]?.name ||
        "origin";
      const dryRun = Boolean(args.dryRun);
      const q = s.remoteQuotas[targetName];
      const walCount = q?.walCount ?? 12;
      const walSegmentsCompacted = Math.max(0, walCount - 1);
      const eventsCompacted = walSegmentsCompacted * 9;
      const bytesWritten = walSegmentsCompacted > 0 ? 48_200 : 0;
      const epochId =
        walSegmentsCompacted > 0
          ? `${String((q?.epochCount ?? 2) + 1).padStart(16, "0")}-${randomShortHex()}`
          : null;

      if (!dryRun && q && walSegmentsCompacted > 0) {
        q.epochCount = (q.epochCount ?? 2) + 1;
        q.epochsBytes = (q.epochsBytes ?? 18_000) + bytesWritten;
        q.walCount = 1;
        emitDemoEvent("quota:invalidated", { remoteName: targetName });
      }
      return {
        dryRun,
        epochId,
        walSegmentsCompacted,
        eventsCompacted,
        bytesWritten,
      } satisfies CompactRemoteResult as T;
    }

    case "gc_remote": {
      const targetName =
        (typeof args.remoteName === "string" && args.remoteName.trim()) ||
        s.config.defaultRemote ||
        s.remotes[0]?.name ||
        "origin";
      const dryRun = Boolean(args.dryRun);
      const pruneOldWals = args.pruneOldWals !== false;
      const pruneOrphanChunks = args.pruneOrphanChunks !== false;
      const graceDays = typeof args.graceDays === "number" ? args.graceDays : 7;
      const q = s.remoteQuotas[targetName];

      const walsDeleted = pruneOldWals ? Math.max(0, (q?.supersededBundleCount ?? 4)) : 0;
      const chunksDeleted = pruneOrphanChunks ? Math.max(0, (q?.orphanBlobCount ?? 3)) : 0;
      const walBytes = pruneOldWals ? (q?.supersededBundlesBytes ?? 42_000_000) : 0;
      const chunkBytes = pruneOrphanChunks ? (q?.orphanBlobsBytes ?? 55_200_000) : 0;
      const bytesReclaimed = walBytes + chunkBytes;
      const skippedWithinGrace = graceDays >= 7 ? 3 : 1;

      if (!dryRun && q && bytesReclaimed > 0) {
        q.totalUsedBytes = Math.max(q.manifestBytes, q.totalUsedBytes - bytesReclaimed);
        if (pruneOldWals) {
          q.walsBytes = Math.max(0, (q.walsBytes ?? 0) - walBytes);
          q.supersededBundlesBytes = 0;
          q.supersededBundleCount = 0;
        }
        if (pruneOrphanChunks) {
          q.chunksBytes = Math.max(0, (q.chunksBytes ?? 0) - chunkBytes);
          q.orphanBlobsBytes = 0;
          q.orphanBlobCount = 0;
        }
        q.reclaimableBytes = Math.max(0, q.reclaimableBytes - bytesReclaimed);
        emitDemoEvent("quota:invalidated", { remoteName: targetName });
      }

      return {
        dryRun,
        walsDeleted,
        chunksDeleted,
        bytesReclaimed,
        skippedWithinGrace,
      } satisfies GcRemoteResult as T;
    }

    case "compact_local_storage": {
      const dryRun = Boolean(args.dryRun);
      const keepRecentHours =
        typeof args.keepRecentHours === "number" &&
        Number.isFinite(args.keepRecentHours) &&
        args.keepRecentHours >= 0
          ? args.keepRecentHours
          : 24;
      const pruneOrphanCas = args.pruneOrphanCas !== false;
      const pending = s.localCoalescePending;

      const identicalSnapshotsRemoved = pending.identicalSnapshotsRemoved;
      const extraLinear = Math.max(0, pending.snapshotsRemoved - identicalSnapshotsRemoved);
      const linearRemoved =
        keepRecentHours > 72 ? Math.floor(extraLinear / 2) : extraLinear;
      const snapshotsRemoved = identicalSnapshotsRemoved + linearRemoved;
      const outboxEventsPruned = snapshotsRemoved > 0 ? pending.outboxEventsPruned : 0;
      const orphanPacksRemoved = pruneOrphanCas ? pending.orphanPacksRemoved : 0;
      const orphanChunksRemoved = pruneOrphanCas ? pending.orphanChunksRemoved : 0;
      const bytesReclaimed =
        snapshotsRemoved === 0 && orphanPacksRemoved === 0 && orphanChunksRemoved === 0
          ? 0
          : pruneOrphanCas
            ? pending.bytesReclaimed
            : Math.round(pending.bytesReclaimed * 0.08);

      if (!dryRun) {
        pending.identicalSnapshotsRemoved = 0;
        pending.snapshotsRemoved = Math.max(0, pending.snapshotsRemoved - snapshotsRemoved);
        pending.outboxEventsPruned = Math.max(0, pending.outboxEventsPruned - outboxEventsPruned);
        if (pruneOrphanCas) {
          pending.orphanPacksRemoved = 0;
          pending.orphanChunksRemoved = 0;
          pending.bytesReclaimed = 0;
        } else {
          pending.bytesReclaimed = Math.max(0, pending.bytesReclaimed - bytesReclaimed);
        }
        const nowIso = new Date().toISOString();
        s.daemonLogs.push(
          `${nowIso.slice(0, 19)}Z [compact-local] coalesced ${snapshotsRemoved} snapshots (${identicalSnapshotsRemoved} identical), pruned ${outboxEventsPruned} outbox events, reclaimed ${bytesReclaimed} B`,
        );
      }

      return {
        dryRun,
        snapshotsRemoved,
        identicalSnapshotsRemoved,
        outboxEventsPruned,
        orphanPacksRemoved,
        orphanChunksRemoved,
        bytesReclaimed,
      } satisfies LocalCoalesceResult as T;
    }

    case "snapshot_now": {
      emitDemoEvent("git:operation-status", { op: "snapshot", running: true });
      const shortSha = randomShortHex();
      const sha = `${shortSha}f4a90b12e30c981d44a21f99a12b0031e`;
      const nowIso = new Date().toISOString();
      const targetSlug = typeof args.sessionSlug === "string" ? args.sessionSlug : "antigravity-23ff7628";
      const targetFp = typeof args.projectFingerprint === "string" ? args.projectFingerprint : "huma-4f91a2";
      const head = s.commits[0];
      const msg =
        typeof args.message === "string" && args.message.trim()
          ? args.message.trim()
          : `Snapshot ${targetSlug}: manual capture`;

      const entry: GitLogEntry = {
        sha,
        shortSha,
        parents: head ? [head.sha] : [],
        refs: [`HEAD -> ${s.gitRefs.headBranch ?? "main"}`],
        branches: [s.gitRefs.headBranch ?? "main"],
        checkpoints: [],
        authorName: s.config.deviceName,
        authorEmail: `${s.config.deviceId}@huma.local`,
        authoredAt: nowIso,
        subject: msg,
        body: "",
        trailers: { "Huma-Device": s.config.deviceName, "Huma-Project": targetFp },
        projectsTouched: [targetFp],
        sessionsTouched: [targetSlug],
        filesCount: 2,
        insertions: 34,
        deletions: 2,
      };
      for (const c of s.commits) {
        c.refs = c.refs.filter((r) => !r.startsWith("HEAD ->"));
      }
      s.commits.unshift(entry);
      s.status.headCommit = sha;
      s.status.headShortSha = shortSha;
      s.gitRefs.headCommit = sha;
      const curBranch = s.gitRefs.localBranches.find((b) => b.isCurrent);
      if (curBranch) {
        curBranch.commitSha = sha;
        curBranch.shortSha = shortSha;
        curBranch.subject = msg;
        curBranch.committedAt = nowIso;
      }

      // If untracked live session was snapshotted, promote it
      const untrackedIdx = s.sessionsData.untrackedLiveSessions.findIndex(
        (u) => u.summary.conversationId === targetSlug || u.projectFingerprint === targetFp,
      );
      if (untrackedIdx !== -1 && args.all) {
        const u = s.sessionsData.untrackedLiveSessions.splice(untrackedIdx, 1)[0];
        const newSlug = `${u.summary.harness}-${u.summary.conversationId.slice(0, 8)}`;
        const meta = {
          schemaVersion: 1,
          id: `sess-${newSlug}`,
          slug: newSlug,
          title: u.summary.title,
          sourceHarness: u.summary.harness,
          sourceConversationId: u.summary.conversationId,
          sourceDevice: s.config.deviceName,
          codeCommitSha: shortSha,
          codeBranch: s.gitRefs.headBranch ?? "main",
          tags: [],
          createdAt: u.summary.updatedAt,
          updatedAt: nowIso,
        };
        s.sessionsData.sessions.unshift({
          projectFingerprint: u.projectFingerprint,
          projectName: u.projectName,
          meta,
          turnCount: u.summary.stepCount ?? 8,
          artifactCount: 0,
          mergeCount: 0,
          lastTurnAt: nowIso,
        });
        s.sessionDetails[`${u.projectFingerprint}/${newSlug}`] = {
          projectFingerprint: u.projectFingerprint,
          meta,
          turns: [
            {
              id: "t-001",
              sequence: 1,
              role: "user",
              sourceHarness: u.summary.harness,
              sourceDevice: s.config.deviceName,
              createdAt: nowIso,
              content: u.summary.title,
            },
          ],
          artifacts: [],
          context: "Snapshot captured from live harness directory.",
          merges: [],
          commits: [
            {
              sha,
              shortSha,
              parents: entry.parents,
              isMerge: false,
              authoredAt: nowIso,
              authorName: s.config.deviceName,
              device: s.config.deviceName,
              fromBranch: s.gitRefs.headBranch ?? "main",
              subject: msg,
              turnsDelta: `+${u.summary.stepCount ?? 8}`,
              strategy: "Initial snapshot",
              filesCount: 2,
            },
          ],
        };
        const liveMatch = s.sessionsData.liveSessions.find(
          (l) => l.summary.conversationId === u.summary.conversationId,
        );
        if (liveMatch) {
          liveMatch.syncState = "synced";
          liveMatch.trackedSlug = newSlug;
        }
        s.status.totalSessions = s.sessionsData.sessions.length;
      } else {
        const detail = s.sessionDetails[`${targetFp}/${targetSlug}`];
        if (detail) {
          detail.commits = detail.commits ?? [];
          detail.commits.unshift({
            sha,
            shortSha,
            parents: entry.parents,
            isMerge: false,
            authoredAt: nowIso,
            authorName: s.config.deviceName,
            device: s.config.deviceName,
            fromBranch: s.gitRefs.headBranch ?? "main",
            subject: msg,
            turnsDelta: "+2",
            strategy: "Local snapshot",
            filesCount: 2,
          });
        }
        const sessSummary = s.sessionsData.sessions.find((x) => x.meta.slug === targetSlug);
        if (sessSummary) {
          sessSummary.turnCount += 2;
          sessSummary.lastTurnAt = nowIso;
        }
      }

      for (const l of s.sessionsData.liveSessions) {
        if (l.trackedSlug === targetSlug || args.all) {
          l.syncState = "synced";
        }
      }

      s.commitDetails[sha] = {
        commit: entry,
        files: [
          {
            status: "M",
            path: `projects/${targetFp}/sessions/${targetSlug}/turns/0070_${s.config.deviceId}_${shortSha.slice(0, 6)}.json`,
            insertions: 30,
            deletions: 0,
            binary: false,
          },
          {
            status: "M",
            path: `projects/${targetFp}/sessions/${targetSlug}/meta.yaml`,
            insertions: 4,
            deletions: 2,
            binary: false,
          },
        ],
        rawDiff: `@@ -1,3 +1,5 @@ projects/${targetFp}/sessions/${targetSlug}/meta.yaml\n-updatedAt: previous\n+updatedAt: ${nowIso}\n+snapshotSource: huma-desktop`,
        semanticDiff: {
          refA: head?.shortSha ?? "",
          refB: shortSha,
          mergeBase: head?.shortSha ?? null,
          hasChanges: true,
          totalFilesChanged: 2,
          otherFiles: [],
          rawDiff: "",
          projects: [
            {
              fingerprint: targetFp,
              kind: "modified",
              metaBefore: s.sessionsData.projects[0].meta,
              metaAfter: s.sessionsData.projects[0].meta,
              sessions: [
                {
                  projectFingerprint: targetFp,
                  sessionSlug: targetSlug,
                  kind: "modified",
                  title:
                    s.sessionsData.sessions.find((x) => x.meta.slug === targetSlug)?.meta.title ??
                    targetSlug,
                  metaBefore: null,
                  metaAfter:
                    s.sessionsData.sessions.find((x) => x.meta.slug === targetSlug)?.meta ?? null,
                  metaChanges: [],
                  turns: [
                    {
                      kind: "added",
                      projectFingerprint: targetFp,
                      sessionSlug: targetSlug,
                      filename: `0070_${s.config.deviceId}.json`,
                      path: `projects/${targetFp}/sessions/${targetSlug}/turns/0070.json`,
                      before: null,
                      after: null,
                      contentPreview: msg,
                    },
                  ],
                  artifacts: [],
                  contextChanged: false,
                  contextDiff: null,
                  mergesAdded: [],
                },
              ],
            },
          ],
        },
      };

      if (s.daemon.state) {
        s.daemon.state.pendingUploadCommits += 1;
        s.daemon.state.pendingUpload = true;
        s.daemon.state.totalCommits += 1;
      }
      emitDemoEvent("daemon:state-changed", s.daemon);
      emitDemoEvent("git:operation-status", { op: "snapshot", running: false });

      return {
        committed: true,
        sha,
        shortSha,
        branch: s.gitRefs.headBranch ?? "main",
        message: msg,
        filesCommitted: 2,
        ingestion: {
          created: 0,
          updated: 1,
          unchanged: 4,
          totalTurnsAdded: 2,
          totalArtifactsWritten: 0,
          artifactsSkipped: 0,
        },
      } satisfies SnapshotResult as T;
    }

    case "checkout_session": {
      const slug = String(args.sessionSlug ?? args.target ?? "session");
      const headId = typeof args.headId === "string" && args.headId ? args.headId : null;
      const mode = String(args.mode ?? "native");
      const to = String(args.to ?? "antigravity");
      const targetConv =
        typeof args.targetConversationId === "string" && args.targetConversationId
          ? args.targetConversationId
          : slug;
      return {
        kind: "session_restored",
        restore: {
          harness: to,
          mode,
          instructions:
            mode === "native" && to === "antigravity"
              ? `Restored ${headId ? `head ${headId} ` : ""}directly in-process (SQLite & sidebar index). Reopen Antigravity Desktop to resume.`
              : `Restored ${slug}${headId ? ` (${headId})` : ""} via ${mode} mode.`,
          handoffPath: mode === "handoff" ? `~/.huma/v2/handoffs/${targetConv}.md` : undefined,
          restoredFiles: [`conversations/${targetConv}.db`],
        },
      } satisfies CheckoutResult as T;
    }

    case "git_list_refs":
      return clone(s.gitRefs) as T;

    case "git_log": {
      const search = String(args.search ?? "").trim().toLowerCase();
      const refName = typeof args.refName === "string" && args.refName ? args.refName : null;
      const limit = typeof args.limit === "number" ? args.limit : 100;
      const skip = typeof args.skip === "number" ? args.skip : 0;

      const filtered = s.commits.filter((c) => {
        if (refName && refName !== "all") {
          const matchesRef =
            c.refs.some((r) => r.includes(refName)) ||
            c.branches.includes(refName) ||
            c.checkpoints.includes(refName) ||
            (refName === "main" && c.parents.length !== 1) ||
            c.subject.includes(refName);
          if (!matchesRef) return false;
        }
        if (search) {
          const hay = `${c.subject} ${c.shortSha} ${c.sha} ${c.authorName} ${Object.values(c.trailers).join(" ")}`.toLowerCase();
          if (!hay.includes(search)) return false;
        }
        return true;
      });
      return clone({
        entries: filtered.slice(skip, skip + limit),
        hasMore: skip + limit < filtered.length,
      } satisfies GitLogResult) as T;
    }

    case "git_commit_detail": {
      const sha = String(args.sha ?? "");
      const detail = s.commitDetails[sha];
      if (detail) return clone(detail) as T;
      const commit = s.commits.find((c) => c.sha === sha || c.shortSha === sha);
      if (!commit) throw { code: "NOT_FOUND", message: `Commit not found: ${sha}` };
      return clone({
        commit,
        files: [],
        rawDiff: "",
        semanticDiff: null,
      } satisfies GitCommitDetail) as T;
    }

    case "git_diff": {
      const first = s.commitDetails[s.commits[0]?.sha ?? ""];
      return clone(
        first?.semanticDiff ?? {
          refA: String(args.refA ?? "HEAD~1"),
          refB: String(args.refB ?? "HEAD"),
          mergeBase: null,
          hasChanges: false,
          totalFilesChanged: 0,
          projects: [],
          otherFiles: [],
          rawDiff: "",
        },
      ) as SemanticDiffResult as T;
    }

    case "git_switch_branch": {
      const name = String(args.name ?? "main");
      s.gitRefs.headBranch = name;
      s.status.branch = name;
      for (const b of s.gitRefs.localBranches) {
        b.isCurrent = b.name === name;
      }
      return { name, isCurrent: true } satisfies BranchInfo as T;
    }

    case "git_create_branch": {
      const name = String(args.name ?? "feature");
      const head = s.commits[0];
      s.gitRefs.localBranches.push({
        name,
        isCurrent: Boolean(args.checkout),
        commitSha: head?.sha ?? "",
        shortSha: head?.shortSha ?? "",
        subject: head?.subject ?? "",
        committedAt: new Date().toISOString(),
        isDeviceBranch: name.startsWith("device/"),
      });
      if (args.checkout) {
        s.gitRefs.headBranch = name;
        for (const b of s.gitRefs.localBranches) b.isCurrent = b.name === name;
      }
      return { name, isCurrent: Boolean(args.checkout) } satisfies BranchInfo as T;
    }

    case "git_delete_branch": {
      const name = String(args.name ?? "");
      s.gitRefs.localBranches = s.gitRefs.localBranches.filter((b) => b.name !== name);
      return { deleted: name } as T;
    }

    case "git_create_checkpoint": {
      const name =
        typeof args.name === "string" && args.name.trim()
          ? args.name.trim()
          : `cp-${new Date().toISOString().slice(11, 16).replace(":", "")}`;
      const tagName = name.startsWith("checkpoint/") ? name : `checkpoint/${name}`;
      const head = s.commits[0];
      if (head) {
        head.checkpoints.push(tagName);
        head.refs.push(`tag: ${tagName}`);
        s.gitRefs.checkpoints.unshift({
          name,
          tagName,
          commitSha: head.sha,
          shortSha: head.shortSha,
          subject: head.subject,
          createdAt: new Date().toISOString(),
        });
      }
      return { name, tagName, commitSha: head?.sha } satisfies CheckpointResult as T;
    }

    case "git_merge": {
      const refName = String(args.refName ?? "");
      const shortSha = randomShortHex();
      const sha = `${shortSha}9988aabbccddeeff0011223344556677`;
      const nowIso = new Date().toISOString();
      const head = s.commits[0];
      const refBranch = s.gitRefs.localBranches.find((b) => b.name === refName);
      const mergeParent = refBranch?.commitSha ?? s.commits[1]?.sha ?? "";
      const subject = `Auto-merge ${refName} into ${s.gitRefs.headBranch ?? "main"} (0 conflicts lost)`;

      const entry: GitLogEntry = {
        sha,
        shortSha,
        parents: [head.sha, ...(mergeParent && mergeParent !== head.sha ? [mergeParent] : [])],
        refs: [`HEAD -> ${s.gitRefs.headBranch ?? "main"}`],
        branches: [s.gitRefs.headBranch ?? "main"],
        checkpoints: [],
        authorName: s.config.deviceName,
        authorEmail: `${s.config.deviceId}@huma.local`,
        authoredAt: nowIso,
        subject,
        body: "",
        trailers: { "Huma-Device": s.config.deviceName, "Huma-Project": "huma-4f91a2" },
        projectsTouched: ["huma-4f91a2"],
        sessionsTouched: ["antigravity-23ff7628"],
        filesCount: 3,
        insertions: 48,
        deletions: 4,
      };
      for (const c of s.commits) c.refs = c.refs.filter((r) => !r.startsWith("HEAD ->"));
      s.commits.unshift(entry);
      if (refBranch) refBranch.ahead = 0;

      const agyDetail = s.sessionDetails["huma-4f91a2/antigravity-23ff7628"];
      if (agyDetail) {
        agyDetail.merges.unshift({
          id: `merge-${shortSha}`,
          mergedAt: nowIso,
          baseCommit: head.shortSha,
          oursBranch: s.gitRefs.headBranch ?? "main",
          oursCommit: head.shortSha,
          theirsBranch: refName,
          theirsCommit: refBranch?.shortSha ?? "9b4e10a",
          strategy: "structural",
          conflictsResolved: [],
          summary: `Folded ${refName} via lossless 3-way merge (+5 turns)`,
        });
        agyDetail.commits = agyDetail.commits ?? [];
        agyDetail.commits.unshift({
          sha,
          shortSha,
          parents: entry.parents,
          isMerge: true,
          authoredAt: nowIso,
          authorName: s.config.deviceName,
          device: s.config.deviceName,
          fromBranch: refName,
          subject,
          turnsDelta: "+5",
          strategy: "Auto 3-way lossless merge",
          filesCount: 3,
        });
      }
      s.sessionsData.sessions[0].mergeCount += 1;

      s.commitDetails[sha] = {
        commit: entry,
        files: [
          { status: "M", path: "projects/huma-4f91a2/sessions/antigravity-23ff7628/turns/0071_merged.json", insertions: 42, deletions: 2, binary: false },
          { status: "A", path: `projects/huma-4f91a2/sessions/antigravity-23ff7628/merges/merge-${shortSha}.yaml`, insertions: 6, deletions: 2, binary: false },
        ],
        rawDiff: `@@ -0,0 +1,4 @@ merges/merge-${shortSha}.yaml\n+theirsBranch: ${refName}\n+strategy: structural\n+conflictsResolved: []\n+lossless: true`,
        semanticDiff: {
          refA: head.shortSha,
          refB: shortSha,
          mergeBase: head.shortSha,
          hasChanges: true,
          totalFilesChanged: 2,
          otherFiles: [],
          rawDiff: "",
          projects: [
            {
              fingerprint: "huma-4f91a2",
              kind: "modified",
              metaBefore: s.sessionsData.projects[0].meta,
              metaAfter: s.sessionsData.projects[0].meta,
              sessions: [
                {
                  projectFingerprint: "huma-4f91a2",
                  sessionSlug: "antigravity-23ff7628",
                  kind: "modified",
                  title: s.sessionsData.sessions[0].meta.title,
                  metaBefore: s.sessionsData.sessions[0].meta,
                  metaAfter: s.sessionsData.sessions[0].meta,
                  metaChanges: [],
                  turns: [
                    {
                      kind: "added",
                      projectFingerprint: "huma-4f91a2",
                      sessionSlug: "antigravity-23ff7628",
                      filename: "0071_merged.json",
                      path: "projects/huma-4f91a2/sessions/antigravity-23ff7628/turns/0071_merged.json",
                      before: null,
                      after: null,
                      contentPreview: `Merged turns from ${refName} with zero loss.`,
                    },
                  ],
                  artifacts: [],
                  contextChanged: false,
                  contextDiff: null,
                  mergesAdded: agyDetail ? [agyDetail.merges[0]] : [],
                },
              ],
            },
          ],
        },
      };

      return {
        status: "merged",
        merged: true,
        conflictsDetected: 0,
        conflictsResolved: 0,
        mergeCommit: sha,
        message: subject,
      } satisfies ReconcileBranchesResult as T;
    }

    case "git_pull": {
      const targetRemote =
        (typeof args.remoteName === "string" && args.remoteName.trim()) ||
        s.config.defaultRemote ||
        s.remotes[0]?.name ||
        "origin";
      emitDemoEvent("git:operation-status", { op: "pull", running: true });
      const hasNewRemoteSession = !s.demoRemotePullApplied;

      if (s.daemon.state) {
        s.daemon.state.phase = "pulling";
        s.daemon.state.lastError = null;
        s.daemon.state.activeRemote = targetRemote;
        s.daemon.state.pullProgress = {
          remoteName: targetRemote,
          stage: hasNewRemoteSession ? "downloading-packs" : "listing",
          completedWaves: hasNewRemoteSession ? 1 : 0,
          totalWaves: hasNewRemoteSession ? 2 : 0,
          completedObjects: hasNewRemoteSession ? 18 : 0,
          totalObjects: hasNewRemoteSession ? 36 : 0,
          downloadedBytes: hasNewRemoteSession ? 14_200_000 : 0,
          totalBytes: hasNewRemoteSession ? 28_400_000 : 0,
          pulledEvents: hasNewRemoteSession ? 7 : 0,
          pulledSessions: hasNewRemoteSession ? 1 : 0,
          pulledTurns: hasNewRemoteSession ? 14 : 0,
          remoteDevices: s.daemon.state.remoteDevicesCount ?? 2,
        };
      }
      emitDemoEvent("daemon:state-changed", s.daemon);
      if (hasNewRemoteSession) {
        emitDemoEvent("sync:pulled", {
          remoteName: targetRemote,
          pulledSessions: 1,
          pulledTurns: 14,
          completedWaves: 1,
          totalWaves: 2,
        });
      }
      await new Promise((r) => setTimeout(r, 90));

      const nowIso = new Date().toISOString();
      let pulledSessions = 0;
      let pulledTurns = 0;

      if (hasNewRemoteSession) {
        s.demoRemotePullApplied = true;
        pulledSessions = 1;
        pulledTurns = 14;
        const pulledSlug = "claude-mac-studio-wave-pull";
        const pulledId = "0195a8f0-1122-7c00-8009-000000000009";
        if (!s.sessionsData.sessions.some((sess) => sess.meta.slug === pulledSlug)) {
          const pulledMeta = {
            schemaVersion: 2,
            id: pulledId,
            slug: pulledSlug,
            title: "Streaming Wave Pull 与跨设备会话同步验证",
            sourceHarness: "claude-code" as HarnessType,
            sourceConversationId: "claude-studio-pull-09",
            sourceDevice: "Mac-Studio",
            codeCommitSha: null,
            codeBranch: "v2",
            tags: ["pull", "cross-device"],
            createdAt: nowIso,
            updatedAt: nowIso,
          };
          const pulledHead: SessionHeadSummary = {
            headId: "head-studio-pull-09",
            sessionId: pulledId,
            ownerDeviceId: "Mac-Studio",
            harness: "claude-code",
            sourceConversationId: "claude-studio-pull-09",
            status: "active",
            turnCount: 14,
            artifactCount: 1,
            hasNativeMirror: true,
            nativeMirrorHydrated: false,
            nativeMirrorRedacted: false,
            lastTurnAt: nowIso,
            updatedAt: nowIso,
          };
          s.sessionsData.sessions.unshift({
            projectFingerprint: "huma-4f91a2",
            projectName: "huma",
            meta: pulledMeta,
            turnCount: 14,
            artifactCount: 1,
            mergeCount: 0,
            lastTurnAt: nowIso,
            sessionId: pulledId,
            originDeviceId: "Mac-Studio",
            headCount: 1,
            heads: [pulledHead],
            dlpRedactionsCount: 0,
            hasUnhydratedMirror: true,
          });
          s.sessionDetails[`huma-4f91a2/${pulledSlug}`] = {
            projectFingerprint: "huma-4f91a2",
            sessionId: pulledId,
            activeHeadId: pulledHead.headId,
            heads: [pulledHead],
            dlpAuditEvents: [],
            meta: pulledMeta,
            turns: [
              {
                id: "t-pull-01",
                sequence: 1,
                role: "user",
                sourceHarness: "claude-code",
                sourceDevice: "Mac-Studio",
                createdAt: nowIso,
                content: "验证从 Mac-Studio 推送的会话能通过分波拉取实时出现在另一台 Mac 上。",
              },
              {
                id: "t-pull-02",
                sequence: 2,
                role: "assistant",
                sourceHarness: "claude-code",
                sourceDevice: "Mac-Studio",
                createdAt: nowIso,
                content: "已完成按波次增量拉取与 SQLite 事务提交，新会话会随波次实时入库。",
              },
            ],
            artifacts: [],
            context: "从 Mac-Studio 拉取同步的跨设备会话。",
            merges: [],
            commits: [],
          };
          s.status.totalSessions = s.sessionsData.sessions.length;
        }

        if (s.daemon.state) {
          s.daemon.state.pullProgress = {
            remoteName: targetRemote,
            stage: "applying",
            completedWaves: 2,
            totalWaves: 2,
            completedObjects: 36,
            totalObjects: 36,
            downloadedBytes: 28_400_000,
            totalBytes: 28_400_000,
            pulledEvents: 14,
            pulledSessions: 1,
            pulledTurns: 14,
            remoteDevices: 2,
          };
        }
        emitDemoEvent("daemon:state-changed", s.daemon);
        emitDemoEvent("sync:pulled", {
          remoteName: targetRemote,
          pulledSessions: 1,
          pulledTurns: 14,
          completedWaves: 2,
          totalWaves: 2,
        });
        await new Promise((r) => setTimeout(r, 90));
      }

      if (s.daemon.state) {
        s.daemon.state.phase = "idle";
        s.daemon.state.pullProgress = null;
        s.daemon.state.activeRemote = null;
        s.daemon.state.lastPullAt = nowIso;
        s.daemon.state.lastPullSessions = pulledSessions;
        s.daemon.state.lastPullTurns = pulledTurns;
        s.daemon.state.remoteSessionsCount =
          (s.daemon.state.remoteSessionsCount ?? 2) + pulledSessions;
        s.daemon.state.remoteDevicesCount = Math.max(2, s.daemon.state.remoteDevicesCount ?? 2);
        s.daemon.state.trackedSessionsCount = s.sessionsData.sessions.length;
      }
      s.daemonLogs.push(
        `${nowIso.slice(0, 19)}Z [pull] pulled ${pulledSessions} sessions (${pulledTurns} turns) from ${targetRemote}`,
      );
      emitDemoEvent("daemon:state-changed", s.daemon);
      emitDemoEvent("git:operation-status", { op: "pull", running: false });

      return {
        remote: targetRemote,
        branch: s.gitRefs.headBranch ?? "main",
        pulled: pulledSessions > 0,
        updated: pulledSessions > 0,
        pushed: false,
        diverged: false,
        eventsPulled: pulledSessions > 0 ? 14 : 0,
        pulledSessions,
        pulledTurns,
        turnsIndexed: pulledTurns,
        snapshotsIndexed: pulledSessions,
        message:
          pulledSessions > 0
            ? `Pulled 14 events (${pulledTurns} turns, ${pulledSessions} snapshots) from ${targetRemote}`
            : "Already up to date",
      } satisfies StorageSyncResult as T;
    }

    case "git_push":
      if (s.daemon.state) {
        s.daemon.state.pendingUploadCommits = 0;
        s.daemon.state.pendingUpload = false;
        s.daemon.state.lastUploadAt = new Date().toISOString();
      }
      emitDemoEvent("daemon:state-changed", s.daemon);
      return {
        remote: String(args.remoteName ?? s.config.defaultRemote ?? "origin"),
        branch: s.gitRefs.headBranch ?? "main",
        pushed: true,
        updated: true,
        message: "Pushed cleanly",
      } satisfies StorageSyncResult as T;

    case "git_sync": {
      await runDemoCommand("daemon_sync_now", args);
      return {
        remote: String(args.remoteName ?? s.config.defaultRemote ?? "origin"),
        branch: s.gitRefs.headBranch ?? "main",
        pulled: true,
        pushed: true,
        diverged: false,
        alreadyInProgress: false,
        pulledSessions: 1,
        pulledTurns: 12,
        pushedSessions: 1,
        message: "Synced cleanly",
      } satisfies BidirectionalSyncResult as T;
    }

    case "list_remotes":
      return clone({
        defaultRemote: s.config.defaultRemote,
        remotes: s.remotes,
      } satisfies RemotesListResult) as T;

    case "upsert_remote": {
      const req = args as unknown as UpsertRemoteRequest;
      if (req.provider === "git-remote") {
        throw {
          code: "INVALID_INPUT",
          message:
            "Git repositories are not supported as cloud upload remotes. Use Cloudflare R2, Google Drive, S3, WebDAV, rclone, or a Local Folder instead.",
        };
      }
      const nowIso = new Date().toISOString();
      const existingIdx = s.remotes.findIndex((r) => r.name === req.name);
      const prev = existingIdx >= 0 ? s.remotes[existingIdx] : null;
      const hasNewCreds = Boolean(
        req.accessKeyId ||
          req.secretAccessKey ||
          req.username ||
          req.password ||
          req.bearerToken ||
          req.clientId ||
          req.clientSecret ||
          req.refreshToken ||
          req.accessToken,
      );
      const hasEncryption = req.clearEncryption
        ? false
        : Boolean(req.encryptionPassphrase?.trim()) || Boolean(prev?.hasEncryptionPassphrase);

      const isDefault = Boolean(req.setAsDefault) || s.remotes.length === 0 || Boolean(prev?.isDefault);
      if (isDefault) {
        for (const r of s.remotes) r.isDefault = false;
        s.config.defaultRemote = req.name;
      }

      const item: ConfiguredRemote = {
        name: req.name,
        url: req.url,
        kind: providerToKind(req.provider),
        providerHint: req.provider,
        endpoint: req.endpoint || undefined,
        region: req.region || undefined,
        accountId: req.accountId || undefined,
        hydrationMode: req.hydrationMode ?? prev?.hydrationMode ?? "on-demand",
        encTier:
          req.encTier ?? (hasEncryption ? "e2ee-passphrase" : prev?.encTier ?? "none"),
        quota: req.quota ?? prev?.quota,
        hasStoredCredentials: hasNewCreds || Boolean(prev?.hasStoredCredentials),
        hasEncryptionPassphrase: hasEncryption,
        isDefault,
        updatedAt: nowIso,
      };
      if (existingIdx >= 0) {
        s.remotes[existingIdx] = item;
      } else {
        s.remotes.push(item);
      }
      if (s.config.remotes[req.name]) {
        s.config.remotes[req.name].quota = item.quota;
      }
      return clone(item) as T;
    }

    case "remove_remote": {
      const name = String(args.name ?? "");
      s.remotes = s.remotes.filter((r) => r.name !== name);
      if (s.config.defaultRemote === name) {
        const next = s.remotes[0] ?? null;
        s.config.defaultRemote = next ? next.name : null;
        if (next) next.isDefault = true;
      }
      return { removed: name, nextDefault: s.config.defaultRemote } as T;
    }

    case "set_default_remote": {
      const name = String(args.name ?? "");
      s.config.defaultRemote = name;
      for (const r of s.remotes) {
        r.isDefault = r.name === name;
      }
      return { defaultRemote: name } as T;
    }

    case "verify_remote": {
      const name = String(args.name ?? s.config.defaultRemote ?? "origin");
      const found = s.remotes.find((r) => r.name === name);
      await new Promise((r) => setTimeout(r, 420));
      return {
        remote: name,
        kind: found?.kind ?? "s3",
        url: found?.url ?? "",
        ok: true,
        message: "Reachable (114 ms)",
      } satisfies VerifyRemoteResult as T;
    }

    case "clear_remote_credentials": {
      const name = String(args.name ?? "");
      const found = s.remotes.find((r) => r.name === name);
      if (found) {
        found.hasStoredCredentials = false;
        found.hasEncryptionPassphrase = false;
      }
      return {
        remote: name,
        removedCredentials: true,
        removedPassphrase: true,
      } satisfies ClearRemoteCredentialsResult as T;
    }

    case "mount_cloudflare_oauth": {
      const bucket = String(args.bucket ?? "huma-storage");
      const prefix = typeof args.prefix === "string" && args.prefix ? `/${args.prefix}` : "";
      const remoteName = String(args.remoteName ?? "cf-r2");
      const remote = await runDemoCommand<ConfiguredRemote>("upsert_remote", {
        name: remoteName,
        mode: "add",
        provider: "cf-r2",
        url: `cf-r2://${bucket}${prefix}`,
        setAsDefault: true,
        encryptionPassphrase: args.passphrase,
        quota: args.quota,
      });
      return {
        bucket,
        bucketCreated: false,
        authenticatedViaBrowser: true,
        remote,
      } satisfies MountCloudflareResult as T;
    }

    case "mount_google_drive_oauth": {
      const input = ((args.input ?? args) || {}) as MountGoogleDriveOauthInput;
      const appData = Boolean(input.appData);
      const rawFolder =
        typeof input.folder === "string" ? input.folder.trim() : appData ? "" : "HumaSync";
      const remoteUrl = buildGdriveRemoteUrl(rawFolder, appData);
      const resolvedFolder = remoteUrl.replace(/^gdrive:\/\//i, "");
      const remoteName =
        typeof input.remoteName === "string" && input.remoteName.trim()
          ? input.remoteName.trim()
          : "origin";
      const accountEmail = "demo@gmail.com";
      const remote = await runDemoCommand<ConfiguredRemote>("upsert_remote", {
        name: remoteName,
        mode: "add",
        provider: "gdrive",
        url: remoteUrl,
        setAsDefault: true,
        clientId: input.clientId,
        clientSecret: input.clientSecret,
        refreshToken: "demo-gdrive-refresh-token",
        accountEmail,
        encryptionPassphrase: input.passphrase,
        quota: input.applyFreeTierCap === false ? undefined : DEFAULT_GDRIVE_FREE_QUOTA_POLICY,
      });
      return {
        remote,
        folder: resolvedFolder,
        accountEmail,
        authenticatedViaBrowser: true,
        message: `Mounted Google Drive (${remoteUrl}) as ${accountEmail}`,
      } satisfies MountGoogleDriveOauthResponse as T;
    }

    case "cancel_google_drive_oauth":
      return false as T;

    case "check_tool_availability":
      return clone(s.tools) as T;

    case "update_get_state":
      return clone(s.updateState) as T;

    case "update_check": {
      s.updateState.phase = "checking";
      s.updateState.snoozedUntil = null;
      s.updateState.skippedVersion = null;
      s.updateState.error = undefined;
      emitDemoEvent("update:state-changed", s.updateState);
      await new Promise((r) => setTimeout(r, 550));
      s.updateState.lastCheckedAt = new Date().toISOString();
      s.updateState.phase =
        s.updateState.currentVersion === s.updateState.latestVersion ? "upToDate" : "available";
      emitDemoEvent("update:state-changed", s.updateState);
      return clone(s.updateState) as T;
    }

    case "update_download": {
      if (demoDownloadTimer) clearInterval(demoDownloadTimer);
      const total = s.updateState.assetSizeBytes ?? 19_293_798;
      s.updateState.phase = "downloading";
      s.updateState.totalBytes = total;
      s.updateState.bytesDownloaded = Math.floor(total * 0.12);
      s.updateState.bytesPerSecond = 5_872_025;
      s.updateState.snoozedUntil = null;
      emitDemoEvent("update:state-changed", s.updateState);

      demoDownloadTimer = setInterval(() => {
        if (s.updateState.phase === "downloading") {
          const next = Math.min(total, (s.updateState.bytesDownloaded ?? 0) + Math.floor(total * 0.22));
          s.updateState.bytesDownloaded = next;
          s.updateState.bytesPerSecond = 5_400_000 + Math.floor(Math.random() * 2_200_000);
          if (next >= total) {
            s.updateState.phase = "verifying";
          }
          emitDemoEvent("update:state-changed", s.updateState);
        } else if (s.updateState.phase === "verifying") {
          s.updateState.phase = "unpacking";
          emitDemoEvent("update:state-changed", s.updateState);
        } else if (s.updateState.phase === "unpacking") {
          if (demoDownloadTimer) clearInterval(demoDownloadTimer);
          demoDownloadTimer = null;
          s.updateState.phase = "readyToRestart";
          emitDemoEvent("update:state-changed", s.updateState);
        }
      }, 380);

      return clone(s.updateState) as T;
    }

    case "update_cancel": {
      if (demoDownloadTimer) clearInterval(demoDownloadTimer);
      demoDownloadTimer = null;
      s.updateState.phase = "available";
      s.updateState.bytesDownloaded = 0;
      emitDemoEvent("update:state-changed", s.updateState);
      return clone(s.updateState) as T;
    }

    case "update_install_and_restart": {
      s.updateState.currentVersion = s.updateState.latestVersion ?? s.updateState.currentVersion;
      s.bootstrap.appVersion = s.updateState.currentVersion;
      s.updateState.phase = "upToDate";
      emitDemoEvent("update:state-changed", s.updateState);
      return { launched: true } as T;
    }

    case "update_snooze": {
      const days = typeof args.days === "number" ? args.days : 3;
      const until = new Date(Date.now() + days * 86_400_000).toISOString();
      s.updateState.snoozedUntil = until;
      if (s.config.update) s.config.update.snoozedUntil = until;
      emitDemoEvent("update:state-changed", s.updateState);
      return clone(s.updateState) as T;
    }

    case "update_skip_version": {
      const ver = (args.version as string | null) ?? null;
      s.updateState.skippedVersion = ver;
      if (s.config.update) s.config.update.skippedVersion = ver;
      emitDemoEvent("update:state-changed", s.updateState);
      return clone(s.updateState) as T;
    }

    case "pick_directory":
      return { path: "/Users/dev/Library/CloudStorage/Dropbox/HumaVault" } as T;

    case "open_external_url": {
      const url = String(args.url ?? "");
      if (typeof window !== "undefined" && /^https?:\/\//i.test(url)) {
        window.open(url, "_blank", "noopener,noreferrer");
      }
      return { ok: true } as T;
    }

    case "reveal_in_file_manager":
      return { ok: true } as T;

    case "get_permissions_status": {
      s.permissions.onboardingCompleted = s.bootstrap.onboardingCompleted;
      s.permissions.loginItemEnabled = s.autostart.appAutostartEnabled;
      s.permissions.anyDirectoryDenied = s.permissions.directories.some(
        (entry) => entry.status === "permission_denied",
      );
      return clone(s.permissions) as T;
    }

    case "open_system_permission_settings": {
      const pane = String(args.pane ?? "privacySecurity");
      const opened = s.permissions.platform === "macos";
      return {
        opened,
        pane,
        ...(opened ? {} : { message: "System Settings deep links are macOS-only." }),
      } satisfies OpenPermissionSettingsResponse as T;
    }

    case "complete_onboarding": {
      const initIfNeeded = Boolean(args.initIfNeeded);
      const startDaemon = args.startDaemon !== false;
      const enableAutostart = Boolean(args.enableAutostart);
      const harnessOverrides = (args.harnessOverrides ?? {}) as Partial<Record<HarnessType, boolean>>;

      if (initIfNeeded && !s.bootstrap.initialized) {
        s.bootstrap.initialized = true;
      }
      for (const [harness, enabled] of Object.entries(harnessOverrides) as Array<
        [HarnessType, boolean | undefined]
      >) {
        if (typeof enabled === "boolean") {
          const existing = s.config.harnesses[harness];
          s.config.harnesses[harness] = {
            detected: existing?.detected ?? false,
            dataDir: existing?.dataDir ?? null,
            enabled,
            ...(existing?.detectedAt ? { detectedAt: existing.detectedAt } : {}),
          };
          const item = s.harnesses.find((h) => h.harness === harness);
          if (item) {
            item.enabled = enabled;
          }
        }
      }
      s.bootstrap.onboardingCompleted = true;
      s.permissions.onboardingCompleted = true;
      emitDemoEvent("harnesses:changed", null);

      if (enableAutostart) {
        s.autostart.appAutostartEnabled = true;
        s.permissions.loginItemEnabled = true;
      }

      let daemonStarted = false;
      if (startDaemon && s.bootstrap.initialized) {
        s.daemon.running = true;
        s.daemon.pid = s.daemon.pid ?? 48291;
        if (s.daemon.state) {
          s.daemon.state.status = "running";
          s.daemon.state.paused = false;
          s.daemon.state.phase = "idle";
        }
        daemonStarted = true;
        emitDemoEvent("daemon:state-changed", s.daemon);
      }

      return {
        onboardingCompleted: true,
        initialized: s.bootstrap.initialized,
        daemonStarted,
        autostartEnabled: s.autostart.appAutostartEnabled,
      } satisfies CompleteOnboardingResponse as T;
    }

    case "reset_onboarding": {
      s.bootstrap.onboardingCompleted = false;
      s.permissions.onboardingCompleted = false;
      return { onboardingCompleted: false } satisfies ResetOnboardingResponse as T;
    }

    case "get_remote_quota": {
      const targetName =
        (typeof args.remoteName === "string" && args.remoteName.trim()) ||
        s.config.defaultRemote ||
        s.remotes[0]?.name ||
        "origin";
      const forceRefresh = Boolean(args.forceRefresh);
      const remote = s.remotes.find((r) => r.name === targetName);
      if (!remote) {
        throw { code: "NOT_FOUND", message: `Remote not found: ${targetName}` };
      }
      const hadCached = Boolean(s.remoteQuotas[remote.name]);

      const recompute = (report: RemoteQuotaReport): RemoteQuotaReport => {
        const nowIso = new Date().toISOString();
        const policy = remote.quota ?? report.policy ?? {};
        const maxBytes =
          typeof policy.maxBytes === "number" && policy.maxBytes > 0 ? policy.maxBytes : null;
        const warnPercent = policy.warnPercent ?? 80;
        const capUsagePercent =
          maxBytes !== null
            ? Math.round((report.totalUsedBytes / maxBytes) * 1000) / 10
            : null;
        const freeTier: RemoteFreeTierInfo | null = isR2Remote(remote)
          ? {
              provider: "cloudflare-r2",
              storageLimitBytes: CLOUDFLARE_R2_FREE_STORAGE_BYTES,
              safeRecommendedCapBytes: CLOUDFLARE_R2_SAFE_CAP_BYTES,
              classALimitMonthly: CLOUDFLARE_R2_FREE_CLASS_A_OPS,
              classBLimitMonthly: CLOUDFLARE_R2_FREE_CLASS_B_OPS,
              usagePercent:
                Math.round((report.totalUsedBytes / CLOUDFLARE_R2_FREE_STORAGE_BYTES) * 10000) /
                100,
            }
          : isGdriveRemote(remote)
            ? {
                provider: "google-drive",
                storageLimitBytes: GOOGLE_DRIVE_FREE_STORAGE_BYTES,
                safeRecommendedCapBytes: GOOGLE_DRIVE_SAFE_CAP_BYTES,
                usagePercent:
                  Math.round(
                    (report.totalUsedBytes / GOOGLE_DRIVE_FREE_STORAGE_BYTES) * 10000,
                  ) / 100,
              }
            : null;

        const fromCache = !forceRefresh && hadCached;
        return {
          ...report,
          remoteName: remote.name,
          remoteUrl: remote.url,
          kind: remote.kind,
          measuredAt: fromCache ? report.measuredAt : nowIso,
          cachedAt: fromCache ? (report.cachedAt ?? report.measuredAt) : nowIso,
          fromCache,
          policy,
          freeTier,
          capUsagePercent,
          overWarning:
            capUsagePercent !== null ? capUsagePercent >= warnPercent : false,
          overCap: maxBytes !== null ? report.totalUsedBytes >= maxBytes : false,
        };
      };

      if (!isQuotaSupportedRemote(remote)) {
        return clone({
          remoteName: remote.name,
          remoteUrl: remote.url,
          kind: remote.kind,
          supported: false,
          reason: "Plain Git remotes do not expose an object-store manifest.",
          measuredAt: new Date().toISOString(),
          manifestGeneration: 0,
          totalUsedBytes: 0,
          bundlesBytes: 0,
          bundleCount: 0,
          activeBundlesBytes: 0,
          supersededBundlesBytes: 0,
          supersededBundleCount: 0,
          blobsBytes: 0,
          blobCount: 0,
          referencedBlobsBytes: 0,
          orphanBlobsBytes: 0,
          orphanBlobCount: 0,
          manifestBytes: 0,
          reclaimableBytes: 0,
          activeRefCount: 0,
          freeTier: null,
          policy: remote.quota ?? {},
          capUsagePercent: null,
          overWarning: false,
          overCap: false,
          unfetchedRefs: [],
        } satisfies RemoteQuotaReport) as T;
      }

      const existing = s.remoteQuotas[remote.name] ?? {
        remoteName: remote.name,
        remoteUrl: remote.url,
        kind: remote.kind,
        supported: true,
        measuredAt: new Date().toISOString(),
        manifestGeneration: 4,
        totalUsedBytes: 24_800_000,
        bundlesBytes: 9_600_000,
        bundleCount: 3,
        activeBundlesBytes: 6_200_000,
        supersededBundlesBytes: 3_400_000,
        supersededBundleCount: 2,
        blobsBytes: 15_188_000,
        blobCount: 5,
        referencedBlobsBytes: 12_988_000,
        orphanBlobsBytes: 2_200_000,
        orphanBlobCount: 1,
        manifestBytes: 12_000,
        reclaimableBytes: 5_600_000,
        activeRefCount: 1,
        oldestBlobAt: new Date(Date.now() - 48 * 3_600_000).toISOString(),
        newestBundleAt: new Date().toISOString(),
        freeTier: null,
        policy: remote.quota ?? {},
        capUsagePercent: null,
        overWarning: false,
        overCap: false,
        unfetchedRefs: [],
      };
      const updated = recompute(existing);
      s.remoteQuotas[remote.name] = updated;
      return clone(updated) as T;
    }

    case "set_remote_quota": {
      const targetName = String(args.remoteName ?? "");
      const remote = s.remotes.find((r) => r.name === targetName);
      if (!remote) {
        throw { code: "NOT_FOUND", message: `Remote not found: ${targetName}` };
      }
      const rawPolicy = (args.policy ?? {}) as RemoteQuotaPolicy;
      const resolved: RemoteQuotaPolicy = {
        ...rawPolicy,
        maxBytes:
          rawPolicy.preset === "r2-free"
            ? rawPolicy.maxBytes ?? CLOUDFLARE_R2_SAFE_CAP_BYTES
            : rawPolicy.preset === "gdrive-free"
              ? rawPolicy.maxBytes ?? GOOGLE_DRIVE_SAFE_CAP_BYTES
              : rawPolicy.preset === "unlimited"
                ? null
                : rawPolicy.maxBytes ?? null,
      };
      remote.quota = resolved;
      if (s.config.remotes[targetName]) {
        s.config.remotes[targetName].quota = resolved;
      }
      if (s.remoteQuotas[targetName]) {
        s.remoteQuotas[targetName].policy = resolved;
      }
      return clone(resolved) as T;
    }

    case "rotate_remote": {
      const targetName =
        (typeof args.remoteName === "string" && args.remoteName.trim()) ||
        s.config.defaultRemote ||
        s.remotes[0]?.name ||
        "origin";
      const dryRun = Boolean(args.dryRun);
      const before = await runDemoCommand<RemoteQuotaReport>("get_remote_quota", {
        remoteName: targetName,
      });

      const policyRotate = before.policy.rotate ?? {};
      const compactBundles =
        args.compactBundles !== undefined
          ? Boolean(args.compactBundles)
          : policyRotate.compactBundles ?? true;
      const pruneOrphanBlobs =
        args.pruneOrphans !== undefined
          ? Boolean(args.pruneOrphans)
          : args.pruneOrphanBlobs !== undefined
            ? Boolean(args.pruneOrphanBlobs)
            : policyRotate.pruneOrphanBlobs ?? true;
      const evictOldestBlobs =
        args.evictOldestBlobs !== undefined
          ? Boolean(args.evictOldestBlobs)
          : Boolean(policyRotate.evictOldestBlobs);

      const bundlesRemoved = compactBundles ? before.supersededBundleCount : 0;
      const bundlesFreedBytes = compactBundles ? before.supersededBundlesBytes : 0;
      const orphanBlobsRemoved = pruneOrphanBlobs ? before.orphanBlobCount : 0;
      const orphanBlobsFreedBytes = pruneOrphanBlobs ? before.orphanBlobsBytes : 0;

      let evictedBlobsRemoved = 0;
      let evictedBlobsFreedBytes = 0;
      const afterSafeBytes = Math.max(
        before.manifestBytes,
        before.totalUsedBytes - bundlesFreedBytes - orphanBlobsFreedBytes,
      );
      const maxBytes = before.policy.maxBytes ?? null;
      const targetPct =
        typeof args.targetPercent === "number"
          ? args.targetPercent
          : policyRotate.targetPercent ?? 80;
      if (evictOldestBlobs && maxBytes && afterSafeBytes > (maxBytes * targetPct) / 100) {
        const needed = Math.ceil(afterSafeBytes - (maxBytes * targetPct) / 100);
        evictedBlobsFreedBytes = Math.min(before.referencedBlobsBytes, needed);
        evictedBlobsRemoved = evictedBlobsFreedBytes > 0 ? Math.max(1, Math.min(before.blobCount, 2)) : 0;
      }

      const freedBytes = bundlesFreedBytes + orphanBlobsFreedBytes + evictedBlobsFreedBytes;
      const afterBytes = Math.max(before.manifestBytes, before.totalUsedBytes - freedBytes);
      const nextReport: RemoteQuotaReport = {
        ...before,
        measuredAt: new Date().toISOString(),
        totalUsedBytes: afterBytes,
        bundlesBytes: Math.max(0, before.bundlesBytes - bundlesFreedBytes),
        bundleCount: Math.max(1, before.bundleCount - bundlesRemoved),
        supersededBundlesBytes: Math.max(0, before.supersededBundlesBytes - bundlesFreedBytes),
        supersededBundleCount: Math.max(0, before.supersededBundleCount - bundlesRemoved),
        blobsBytes: Math.max(0, before.blobsBytes - orphanBlobsFreedBytes - evictedBlobsFreedBytes),
        blobCount: Math.max(0, before.blobCount - orphanBlobsRemoved - evictedBlobsRemoved),
        referencedBlobsBytes: Math.max(0, before.referencedBlobsBytes - evictedBlobsFreedBytes),
        orphanBlobsBytes: Math.max(0, before.orphanBlobsBytes - orphanBlobsFreedBytes),
        orphanBlobCount: Math.max(0, before.orphanBlobCount - orphanBlobsRemoved),
        reclaimableBytes: Math.max(
          0,
          before.reclaimableBytes - bundlesFreedBytes - orphanBlobsFreedBytes,
        ),
        capUsagePercent:
          maxBytes !== null ? Math.round((afterBytes / maxBytes) * 1000) / 10 : null,
        overWarning:
          maxBytes !== null
            ? (afterBytes / maxBytes) * 100 >= (before.policy.warnPercent ?? 80)
            : false,
        overCap: maxBytes !== null ? afterBytes >= maxBytes : false,
        freeTier: before.freeTier
          ? {
              ...before.freeTier,
              usagePercent:
                Math.round(
                  (afterBytes /
                    (before.freeTier.storageLimitBytes || CLOUDFLARE_R2_FREE_STORAGE_BYTES)) *
                    10000,
                ) / 100,
            }
          : null,
      };

      if (!dryRun) {
        s.remoteQuotas[targetName] = nextReport;
      }

      return clone({
        remoteName: targetName,
        dryRun,
        beforeBytes: before.totalUsedBytes,
        afterBytes,
        freedBytes,
        compactedBundleKey: bundlesRemoved > 0 ? `bundles/compact-${randomShortHex()}.bundle` : null,
        bundlesRemoved,
        bundlesFreedBytes,
        orphanBlobsRemoved,
        orphanBlobsFreedBytes,
        evictedBlobsRemoved,
        evictedBlobsFreedBytes,
        skippedUnfetchedRefs: [],
        quotaAfter: nextReport,
      } satisfies RemoteRotateResult) as T;
    }

    case "open_main_window": {
      const rawView =
        typeof args.view === "string" && args.view.trim() ? args.view.trim() : undefined;
      const harness =
        typeof args.harness === "string" && args.harness.trim() ? args.harness.trim() : undefined;
      const rawTab = typeof args.tab === "string" && args.tab.trim() ? args.tab.trim() : undefined;
      const openUpdateModal =
        typeof args.openUpdateModal === "boolean" ? args.openUpdateModal : undefined;
      const view = rawView ?? (openUpdateModal ? "settings" : undefined);
      const tab = rawTab ?? (openUpdateModal && view === "settings" ? "updates" : undefined);
      if (view) {
        const navPayload: NavNavigateEvent = {
          view,
          ...(harness ? { harness: harness as HarnessType } : {}),
          ...(tab ? { tab } : {}),
          ...(openUpdateModal !== undefined ? { openUpdateModal } : {}),
        };
        emitDemoEvent("huma:navigate", navPayload);
        emitDemoEvent("nav:navigate", navPayload);
      }
      return undefined as T;
    }

    case "hide_popover":
    case "quit_app":
    case "set_popover_appearance":
      return undefined as T;

    case "set_popover_pinned": {
      demoPopoverPinned = Boolean(args.pinned);
      return { pinned: demoPopoverPinned } as T;
    }

    case "get_activity_heatmap": {
      const harness =
        typeof args.harness === "string" && args.harness.trim() ? args.harness.trim() : null;
      const days = typeof args.days === "number" ? args.days : 182;
      return buildDemoActivityHeatmap(harness, days) as T;
    }

    case "preview_uninstall": {
      const options = (args.options ?? {}) as Partial<UninstallOptions>;
      const removeCli = options.removeCli !== false;
      const purgeData = Boolean(options.purgeData);
      const home = "/Users/dev";
      const humaHome = `${home}/.huma`;
      const items: UninstallPlanItem[] = [
        {
          kind: "daemon",
          label: "Huma Sync Daemon",
          path: `${humaHome}/daemon.pid`,
          exists: s.daemon.running,
        },
        {
          kind: "autostart",
          label: "Login Item & LaunchAgent",
          path: `${home}/Library/LaunchAgents/dev.huma.daemon.plist`,
          exists: s.autostart.daemonLaunchAgentInstalled,
        },
        {
          kind: "app",
          label: "Huma Desktop App",
          path: "/Applications/Huma.app",
          exists: true,
        },
        {
          kind: "cache",
          label: "Desktop Cache & Preferences",
          path: `${home}/Library/Caches/dev.huma.menubar`,
          exists: true,
        },
      ];
      if (removeCli) {
        items.push(
          {
            kind: "cli",
            label: "Bundled CLI (~/.local/bin/huma)",
            path: `${home}/.local/bin/huma`,
            exists: Boolean(s.tools.humaCli),
          },
          {
            kind: "cli",
            label: "Huma CLI (~/.huma/bin/huma)",
            path: `${humaHome}/bin/huma`,
            exists: false,
          },
        );
      }
      if (purgeData) {
        items.push({
          kind: "data",
          label: "Local Session Repository & Credentials",
          path: humaHome,
          exists: s.bootstrap.initialized,
        });
      }
      return clone({
        items,
        appBundlePath: "/Applications/Huma.app",
        humaHome,
        dataSizeBytes: s.bootstrap.initialized ? 184_500_000 : 0,
      } satisfies UninstallPreviewResponse) as T;
    }

    case "execute_uninstall": {
      const options = (args.options ?? {}) as Partial<UninstallOptions>;
      const removeCli = options.removeCli !== false;
      const purgeData = Boolean(options.purgeData);
      const home = "/Users/dev";
      const humaHome = `${home}/.huma`;

      s.daemon.running = false;
      s.daemon.pid = null;
      if (s.daemon.state) {
        s.daemon.state.status = "stopped";
        s.daemon.state.paused = false;
        s.daemon.state.phase = "idle";
      }
      s.autostart.appAutostartEnabled = false;
      s.autostart.daemonLaunchAgentInstalled = false;
      s.autostart.daemonLaunchAgentLoaded = false;

      const removedImmediately: string[] = [
        `${home}/Library/LaunchAgents/dev.huma.daemon.plist`,
      ];
      if (removeCli && s.tools.humaCli) {
        s.tools.humaCli = false;
        s.tools.humaCliPath = null;
        s.bootstrap.cliVersion = null;
        removedImmediately.push(`${home}/.local/bin/huma`);
      }

      const scheduledForExit: string[] = [
        "/Applications/Huma.app",
        `${home}/Library/Caches/dev.huma.menubar`,
      ];
      if (purgeData) {
        scheduledForExit.push(humaHome);
      }

      emitDemoEvent("daemon:state-changed", s.daemon);
      return clone({
        started: true,
        removedImmediately,
        scheduledForExit,
      } satisfies UninstallExecuteResponse) as T;
    }

    case "tailscale_status": {
      return clone(demoTailscaleState) as T;
    }

    case "tailscale_connect": {
      const req = (args?.request ?? {}) as TailscaleConnectRequest;
      const hostname = (req.hostname ?? demoTailscaleState.settings.hostname).trim() || "huma-macbook-pro";
      const controlUrl = (req.controlUrl ?? demoTailscaleState.settings.controlUrl).trim();
      demoTailscaleState = {
        ...demoTailscaleState,
        backendState: "Running",
        authUrl: null,
        lastError: null,
        settings: {
          ...demoTailscaleState.settings,
          enabled: true,
          hostname,
          controlUrl,
          allowPeerInbound: req.allowPeerInbound ?? demoTailscaleState.settings.allowPeerInbound,
          tunnelPrivateRemotes:
            req.tunnelPrivateRemotes ?? demoTailscaleState.settings.tunnelPrivateRemotes,
        },
        hasSavedAuthKey: Boolean(req.authKey?.trim()) || demoTailscaleState.hasSavedAuthKey,
        selfNode: {
          id: "n-self-macbook",
          hostname,
          dnsName: `${hostname}.tail9f2c.ts.net`,
          tailscaleIps: ["100.64.0.10"],
          online: true,
          tailnetName: controlUrl ? "headscale.local" : "jonty.github",
          loginName: "jonty@github",
          displayName: "Jonty",
          userId: 1001,
        },
        peers: [
          {
            id: "n-peer-macstudio",
            hostname: "huma-mac-studio",
            dnsName: "huma-mac-studio.tail9f2c.ts.net",
            tailscaleIps: ["100.64.0.18"],
            online: true,
            sameUser: true,
            os: "macOS",
            curAddr: "192.168.1.42:41641",
            relay: "hkg",
            connectionKind: "direct",
            lastSeen: new Date().toISOString(),
            isHumaPeer: true,
            humaDeviceId: "mac-studio-home",
            humaDeviceName: "Mac Studio (Home)",
            humaVersion: "2.4.2",
            humaSessionCount: 164,
            humaHeadCount: 218,
            humaLatestHlc: "0000000000000000000000",
            latencyMs: 9,
            probeError: null,
            lastSyncedAt: null,
            syncing: false,
          },
          {
            id: "n-peer-nas",
            hostname: "home-nas",
            dnsName: "home-nas.tail9f2c.ts.net",
            tailscaleIps: ["100.64.0.50"],
            online: true,
            sameUser: true,
            os: "linux",
            curAddr: "192.168.1.50:41641",
            relay: "hkg",
            connectionKind: "direct",
            lastSeen: new Date().toISOString(),
            isHumaPeer: false,
            lastSyncedAt: null,
            syncing: false,
          },
        ],
      };
      emitDemoEvent("tailscale:state-changed", clone(demoTailscaleState));
      return clone(demoTailscaleState) as T;
    }

    case "tailscale_disconnect": {
      demoTailscaleState = {
        ...demoTailscaleState,
        backendState: "Stopped",
        authUrl: null,
        settings: { ...demoTailscaleState.settings, enabled: false },
        selfNode: null,
        peers: [],
        syncingPeerId: null,
      };
      emitDemoEvent("tailscale:state-changed", clone(demoTailscaleState));
      return clone(demoTailscaleState) as T;
    }

    case "tailscale_logout": {
      demoTailscaleState = {
        ...demoTailscaleState,
        backendState: "Stopped",
        authUrl: null,
        lastError: null,
        hasSavedAuthKey: false,
        settings: { ...demoTailscaleState.settings, enabled: false },
        selfNode: null,
        peers: [],
        lastSyncAt: null,
        syncingPeerId: null,
      };
      emitDemoEvent("tailscale:state-changed", clone(demoTailscaleState));
      return clone(demoTailscaleState) as T;
    }

    case "tailscale_update_settings": {
      const patch = (args?.patch ?? {}) as TailscaleSettingsPatch;
      demoTailscaleState = {
        ...demoTailscaleState,
        settings: {
          ...demoTailscaleState.settings,
          ...(patch.autoConnect !== undefined ? { autoConnect: patch.autoConnect } : {}),
          ...(patch.autoSync !== undefined ? { autoSync: patch.autoSync } : {}),
          ...(patch.allowPeerInbound !== undefined
            ? { allowPeerInbound: patch.allowPeerInbound }
            : {}),
          ...(patch.tunnelPrivateRemotes !== undefined
            ? { tunnelPrivateRemotes: patch.tunnelPrivateRemotes }
            : {}),
          ...(patch.hostname !== undefined ? { hostname: patch.hostname } : {}),
          ...(patch.controlUrl !== undefined ? { controlUrl: patch.controlUrl } : {}),
        },
        hasSavedAuthKey: patch.clearAuthKey
          ? false
          : patch.authKey?.trim()
            ? true
            : demoTailscaleState.hasSavedAuthKey,
      };
      emitDemoEvent("tailscale:state-changed", clone(demoTailscaleState));
      return clone(demoTailscaleState) as T;
    }

    case "tailscale_refresh_peers": {
      emitDemoEvent("tailscale:state-changed", clone(demoTailscaleState));
      return clone(demoTailscaleState) as T;
    }

    case "tailscale_sync_peer": {
      const peerId = typeof args?.peerId === "string" ? args.peerId : null;
      const nowIso = new Date().toISOString();
      const targetPeers = demoTailscaleState.peers.filter((p) =>
        peerId ? p.id === peerId : p.sameUser && p.online && p.isHumaPeer,
      );
      demoTailscaleState = {
        ...demoTailscaleState,
        lastSyncAt: nowIso,
        peers: demoTailscaleState.peers.map((p) =>
          targetPeers.some((tp) => tp.id === p.id) ? { ...p, lastSyncedAt: nowIso } : p,
        ),
      };
      emitDemoEvent("tailscale:state-changed", clone(demoTailscaleState));
      return clone({
        syncedPeers: targetPeers.length,
        totalPulledEvents: targetPeers.length * 4,
        totalPulledSessions: targetPeers.length * 2,
        totalPulledTurns: targetPeers.length * 6,
        totalDownloadedBytes: targetPeers.length * 14_200,
        reports: targetPeers.map((p) => ({
          peerId: p.id,
          peerName: p.humaDeviceName ?? p.hostname,
          peerDeviceId: p.humaDeviceId ?? p.id,
          pulledEvents: 4,
          pulledSessions: 2,
          pulledTurns: 6,
          downloadedPacks: 2,
          downloadedChunks: 1,
          downloadedBytes: 14_200,
          nudgedPeer: true,
          serverLatestHlc: p.humaLatestHlc ?? null,
        })),
        errors: [],
      } satisfies TailscaleSyncPeersResult) as T;
    }

    default:
      throw { code: "UNKNOWN_COMMAND", message: `Unsupported demo command: ${cmd}` };
  }
}

// =============================================================================
// Unified Typed IPC Client (Tauri v2 + Standalone Browser Preview Fallback)
// =============================================================================

let tauriCorePromise: Promise<typeof import("@tauri-apps/api/core")> | null = null;
let tauriEventPromise: Promise<typeof import("@tauri-apps/api/event")> | null = null;

function loadTauriCore() {
  if (!tauriCorePromise) {
    tauriCorePromise = import("@tauri-apps/api/core");
  }
  return tauriCorePromise;
}

function loadTauriEvent() {
  if (!tauriEventPromise) {
    tauriEventPromise = import("@tauri-apps/api/event");
  }
  return tauriEventPromise;
}

export async function invokeCommand<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  if (isTauriRuntime()) {
    const { invoke } = await loadTauriCore();
    return invoke<T>(cmd, args);
  }
  return runDemoCommand<T>(cmd, args);
}

export async function subscribeEvent<K extends EventName>(
  event: K,
  handler: (payload: EventPayloadMap[K]) => void,
): Promise<UnlistenFn> {
  if (isTauriRuntime()) {
    const { listen } = await loadTauriEvent();
    return listen<EventPayloadMap[K]>(event, (ev) => handler(ev.payload));
  }
  let set = demoListeners.get(event);
  if (!set) {
    set = new Set();
    demoListeners.set(event, set);
  }
  const wrapped = handler as (payload: unknown) => void;
  set.add(wrapped);
  return () => {
    set?.delete(wrapped);
  };
}

export const humaApi = {
  // 3.1 App, Overview & Config
  getAppBootstrap: () => invokeCommand<AppBootstrap>("get_app_bootstrap"),
  initHuma: (args?: { defaultBranch?: string; deviceId?: string; deviceName?: string }) =>
    invokeCommand<InitHumaResult>("init_huma", args),
  getStatus: (args?: { includeLive?: boolean }) =>
    invokeCommand<StatusReport>("get_status", args),
  getConfig: () => invokeCommand<HumaConfig>("get_config"),
  updateConfig: (patch: ConfigPatch) =>
    invokeCommand<HumaConfig>("update_config", { patch }),
  setLanguage: (locale: LanguagePreference) =>
    invokeCommand<{ locale: Locale; savedLanguage: Locale | null }>("set_language", { locale }),
  detectHarnesses: () => invokeCommand<DetectHarnessesResult>("detect_harnesses"),
  setHarnessEnabled: (harness: HarnessType, enabled: boolean) =>
    invokeCommand<HumaConfig>("set_harness_enabled", { harness, enabled }),
  setHarnessAutoMirror: (harness: HarnessType, autoMirror: boolean) =>
    invokeCommand<HumaConfig>("set_harness_auto_mirror", { harness, autoMirror }),
  setHarnessAutoMirrorMode: (harness: HarnessType, mode: AutoMirrorMode) =>
    invokeCommand<HumaConfig>("set_harness_auto_mirror_mode", { harness, mode }),
  runAutoMirrorNow: (harness?: HarnessType) =>
    invokeCommand<AutoMirrorRunReport>(
      "run_auto_mirror_now",
      harness ? { harness } : {},
    ),
  clearHarnessAutoMirrors: (harness: HarnessType) =>
    invokeCommand<ClearAutoMirrorReport>("clear_harness_auto_mirrors", { harness }),
  setupAntigravitySkill: (uninstall = false) =>
    invokeCommand<SetupAntigravitySkillResult>("setup_antigravity_skill", { uninstall }),

  // 3.2 Daemon & Autostart
  getDaemonStatus: () => invokeCommand<DaemonStatusReport>("get_daemon_status"),
  daemonStart: (args?: {
    intervalSeconds?: number;
    idleSeconds?: number;
    remoteName?: string;
    autoPush?: boolean;
  }) => invokeCommand<DaemonStatusReport>("daemon_start", args),
  daemonStop: () => invokeCommand<DaemonStopResult>("daemon_stop"),
  daemonPause: () => invokeCommand<DaemonPauseResult>("daemon_pause"),
  daemonResume: () => invokeCommand<DaemonPauseResult>("daemon_resume"),
  daemonSyncNow: (args?: { remoteName?: string; autoPush?: boolean }) =>
    invokeCommand<DaemonSyncNowResult>("daemon_sync_now", args),
  getDaemonLogs: (tailLines = 200) =>
    invokeCommand<DaemonLogsResult>("get_daemon_logs", { tailLines }),
  getAutostartStatus: () => invokeCommand<AutostartStatus>("get_autostart_status"),
  setAppAutostart: (enabled: boolean) =>
    invokeCommand<{ enabled: boolean }>("set_app_autostart", { enabled }),

  // 3.3 Sessions & Checkout
  listSessions: (args?: {
    projectFingerprint?: string;
    harness?: HarnessType;
    includeLive?: boolean;
    includeSubagents?: boolean;
  }) => invokeCommand<ListSessionsResult>("list_sessions", args),
  getSessionDetail: (args: {
    projectFingerprint: string;
    sessionSlug: string;
    sessionId?: string;
    headId?: string;
    refName?: string;
  }) => invokeCommand<SessionDetail>("get_session_detail", args),
  hydrateHead: (args: { sessionId: string; headId: string; remoteName?: string }) =>
    invokeCommand<HydrateHeadResult>("hydrate_head", args),
  synthesizeHeads: (args: {
    sessionId: string;
    sourceHeadIds: string[];
    title?: string;
    summary?: string;
    targetHarness?: HarnessType;
  }) => invokeCommand<SynthesizeHeadsResult>("synthesize_heads", args),
  searchSessions: (args: {
    query: string;
    projectFingerprint?: string;
    harness?: HarnessType;
    limit?: number;
  }) => invokeCommand<SearchSessionsResult>("search_sessions", args),
  getDlpAudit: (args?: { sessionId?: string; headId?: string; limit?: number }) =>
    invokeCommand<DlpAuditEvent[]>("get_dlp_audit", args),
  snapshotNow: (args?: {
    message?: string;
    all?: boolean;
    projectFingerprint?: string;
    sessionSlug?: string;
    harness?: HarnessType;
    includeFullTranscript?: boolean;
    includeLargeArtifacts?: boolean;
  }) => invokeCommand<SnapshotResult>("snapshot_now", args),
  checkoutSession: (args: {
    target: string;
    projectFingerprint?: string;
    sessionSlug?: string;
    sessionId?: string;
    headId?: string;
    targetConversationId?: string;
    to?: HarnessType | "handoff";
    mode?: "auto" | "native" | "conversation-service" | "handoff" | "agy-cli";
    force?: boolean;
    dryRun?: boolean;
    outDir?: string;
  }) => invokeCommand<CheckoutResult>("checkout_session", args),

  // 3.4 Git GUI
  gitListRefs: () => invokeCommand<GitRefsResult>("git_list_refs"),
  gitLog: (args?: {
    limit?: number;
    skip?: number;
    all?: boolean;
    refName?: string;
    projectFingerprint?: string;
    search?: string;
  }) => invokeCommand<GitLogResult>("git_log", args),
  gitCommitDetail: (args: { sha: string; includeSemanticDiff?: boolean }) =>
    invokeCommand<GitCommitDetail>("git_commit_detail", args),
  gitDiff: (args?: {
    refA?: string;
    refB?: string;
    projectFingerprint?: string;
    pathFilter?: string;
  }) => invokeCommand<SemanticDiffResult>("git_diff", args),
  gitSwitchBranch: (name: string) =>
    invokeCommand<BranchInfo>("git_switch_branch", { name }),
  gitCreateBranch: (args: { name: string; fromRef?: string; checkout?: boolean }) =>
    invokeCommand<BranchInfo>("git_create_branch", args),
  gitDeleteBranch: (args: { name: string; force?: boolean }) =>
    invokeCommand<{ deleted: string }>("git_delete_branch", args),
  gitCreateCheckpoint: (args?: {
    name?: string;
    message?: string;
    projectFingerprint?: string;
    sessionSlug?: string;
  }) => invokeCommand<CheckpointResult>("git_create_checkpoint", args),
  gitMerge: (args: { refName: string; message?: string; dryRun?: boolean }) =>
    invokeCommand<ReconcileBranchesResult>("git_merge", args),
  gitPull: (args?: { remoteName?: string; branch?: string; autoMerge?: boolean }) =>
    invokeCommand<StorageSyncResult>("git_pull", args),
  gitPush: (args?: {
    remoteName?: string;
    branch?: string;
    force?: boolean;
    autoForkOnDiverge?: boolean;
  }) => invokeCommand<StorageSyncResult>("git_push", args),
  gitSync: (args?: {
    remoteName?: string;
    branch?: string;
    commitFirst?: boolean;
    autoMerge?: boolean;
    autoForkOnDiverge?: boolean;
  }) => invokeCommand<BidirectionalSyncResult>("git_sync", args),

  // 3.5 Remotes & E2EE
  listRemotes: () => invokeCommand<RemotesListResult>("list_remotes"),
  upsertRemote: (req: UpsertRemoteRequest) =>
    invokeCommand<ConfiguredRemote>("upsert_remote", req as unknown as Record<string, unknown>),
  removeRemote: (name: string) =>
    invokeCommand<{ removed: string; nextDefault: string | null }>("remove_remote", { name }),
  setDefaultRemote: (name: string) =>
    invokeCommand<{ defaultRemote: string }>("set_default_remote", { name }),
  verifyRemote: (name?: string) =>
    invokeCommand<VerifyRemoteResult>("verify_remote", name ? { name } : {}),
  clearRemoteCredentials: (name: string) =>
    invokeCommand<ClearRemoteCredentialsResult>("clear_remote_credentials", { name }),
  mountCloudflareOauth: (args: {
    bucket: string;
    prefix?: string;
    remoteName?: string;
    passphrase?: string;
    relogin?: boolean;
    pullAfter?: boolean;
    quota?: RemoteQuotaPolicy;
  }) => invokeCommand<MountCloudflareResult>("mount_cloudflare_oauth", args),
  mountGoogleDriveOauth: (input: MountGoogleDriveOauthInput) =>
    invokeCommand<MountGoogleDriveOauthResponse>("mount_google_drive_oauth", { input }),
  cancelGoogleDriveOauth: () => invokeCommand<boolean>("cancel_google_drive_oauth"),
  getRemoteQuota: (remoteName?: string, options?: { forceRefresh?: boolean }) =>
    invokeCommand<RemoteQuotaReport>("get_remote_quota", {
      ...(remoteName ? { remoteName } : {}),
      ...(options?.forceRefresh !== undefined ? { forceRefresh: options.forceRefresh } : {}),
    }),
  setRemoteQuota: (remoteName: string, policy: RemoteQuotaPolicy) =>
    invokeCommand<RemoteQuotaPolicy>("set_remote_quota", { remoteName, policy }),
  rotateRemote: (args?: {
    remoteName?: string;
    dryRun?: boolean;
    compactBundles?: boolean;
    pruneOrphanBlobs?: boolean;
    evictOldestBlobs?: boolean;
    maxAgeDays?: number;
    keepBundles?: number;
    targetPercent?: number;
  }) =>
    invokeCommand<RemoteRotateResult>("rotate_remote", {
      remoteName: args?.remoteName,
      dryRun: args?.dryRun,
      compactBundles: args?.compactBundles,
      pruneOrphans: args?.pruneOrphanBlobs,
      evictOldestBlobs: args?.evictOldestBlobs,
      maxAgeDays: args?.maxAgeDays,
      keepBundles: args?.keepBundles,
      targetPercent: args?.targetPercent,
    }),
  compactRemote: (args?: {
    remoteName?: string;
    dryRun?: boolean;
    minWalSegments?: number;
  }) => invokeCommand<CompactRemoteResult>("compact_remote", args),
  gcRemote: (args?: {
    remoteName?: string;
    dryRun?: boolean;
    graceDays?: number;
    pruneOldWals?: boolean;
    pruneOrphanChunks?: boolean;
  }) => invokeCommand<GcRemoteResult>("gc_remote", args),
  checkToolAvailability: () => invokeCommand<ToolAvailability>("check_tool_availability"),

  // 3.5b v1 -> v2 Migration & Git Layout Export
  getV1MigrationStatus: () =>
    invokeCommand<V1MigrationStatus>("get_v1_migration_status"),
  runV1Migration: (args?: { passphrase?: string; overwrite?: boolean }) =>
    invokeCommand<V1MigrationReport>("run_v1_migration", args),
  exportGitLayout: (args: {
    outDir: string;
    projectFingerprint?: string;
    sessionId?: string;
    includeArchived?: boolean;
  }) => invokeCommand<ExportGitLayoutResult>("export_git_layout", args),
  compactLocalStorage: (options?: {
    dryRun?: boolean;
    keepRecentHours?: number;
    pruneOrphanCas?: boolean;
  }) => invokeCommand<LocalCoalesceResult>("compact_local_storage", options),

  // 3.6 Updates & System Utilities
  updateGetState: () => invokeCommand<DesktopUpdateState>("update_get_state"),
  updateCheck: (manual = true) =>
    invokeCommand<DesktopUpdateState>("update_check", { manual }),
  updateDownload: () => invokeCommand<DesktopUpdateState>("update_download"),
  updateCancel: () => invokeCommand<DesktopUpdateState>("update_cancel"),
  updateInstallAndRestart: () =>
    invokeCommand<{ launched: boolean }>("update_install_and_restart"),
  updateSnooze: (days = 3) =>
    invokeCommand<DesktopUpdateState>("update_snooze", { days }),
  updateSkipVersion: (version: string | null) =>
    invokeCommand<DesktopUpdateState>("update_skip_version", { version }),
  pickDirectory: (args?: { title?: string; defaultPath?: string }) =>
    invokeCommand<{ path: string | null }>("pick_directory", args),
  openExternalUrl: (url: string) =>
    invokeCommand<{ ok: boolean }>("open_external_url", { url }),
  revealInFileManager: (path: string) =>
    invokeCommand<{ ok: boolean }>("reveal_in_file_manager", { path }),

  // 3.7 Permissions & Onboarding
  getPermissionsStatus: () =>
    invokeCommand<PermissionsStatusReport>("get_permissions_status"),
  openSystemPermissionSettings: (pane: PermissionPane) =>
    invokeCommand<OpenPermissionSettingsResponse>("open_system_permission_settings", { pane }),
  completeOnboarding: (args?: CompleteOnboardingRequest) =>
    invokeCommand<CompleteOnboardingResponse>("complete_onboarding", {
      startDaemon: args?.startDaemon,
      enableAutostart: args?.enableAutostart,
      initIfNeeded: args?.initIfNeeded,
      harnessOverrides: args?.harnessOverrides,
    }),
  resetOnboarding: () =>
    invokeCommand<ResetOnboardingResponse>("reset_onboarding"),
  previewUninstall: (options: UninstallOptions) =>
    invokeCommand<UninstallPreviewResponse>("preview_uninstall", { options }),
  executeUninstall: (options: UninstallOptions) =>
    invokeCommand<UninstallExecuteResponse>("execute_uninstall", { options }),

  // 3.8 Menu Bar Popover & Window Handoff
  openMainWindow: (
    view?: string,
    harness?: string,
    tabOrOptions?: string | OpenMainWindowOptions,
    openUpdateModal?: boolean,
  ) => {
    const resolvedTab = typeof tabOrOptions === "string" ? tabOrOptions : tabOrOptions?.tab;
    const resolvedOpenUpdateModal =
      typeof tabOrOptions === "object" && tabOrOptions !== null
        ? tabOrOptions.openUpdateModal
        : openUpdateModal;
    return invokeCommand<void>("open_main_window", {
      ...(view ? { view } : {}),
      ...(harness ? { harness } : {}),
      ...(resolvedTab ? { tab: resolvedTab } : {}),
      ...(resolvedOpenUpdateModal !== undefined
        ? { openUpdateModal: resolvedOpenUpdateModal }
        : {}),
    });
  },
  hidePopover: () => invokeCommand<void>("hide_popover"),
  quitApp: () => invokeCommand<void>("quit_app"),
  getActivityHeatmap: (options?: { harness?: string | null; days?: number }) =>
    invokeCommand<ActivityHeatmapReport>("get_activity_heatmap", {
      harness: options?.harness ?? null,
      days: options?.days ?? 182,
    }),
  setPopoverPinned: (pinned: boolean) =>
    invokeCommand<{ pinned: boolean }>("set_popover_pinned", { pinned }),
  setPopoverAppearance: (theme: ThemePreference) =>
    invokeCommand<void>("set_popover_appearance", { theme }),

  // 3.9 Embedded Tailscale Mesh Networking & Direct Peer Sync
  tailscaleStatus: () => invokeCommand<TailscaleStatusReport>("tailscale_status"),
  tailscaleConnect: (request?: TailscaleConnectRequest) =>
    invokeCommand<TailscaleStatusReport>("tailscale_connect", request ? { request } : {}),
  tailscaleDisconnect: () => invokeCommand<TailscaleStatusReport>("tailscale_disconnect"),
  tailscaleLogout: () => invokeCommand<TailscaleStatusReport>("tailscale_logout"),
  tailscaleUpdateSettings: (patch: TailscaleSettingsPatch) =>
    invokeCommand<TailscaleStatusReport>("tailscale_update_settings", { patch }),
  tailscaleRefreshPeers: () => invokeCommand<TailscaleStatusReport>("tailscale_refresh_peers"),
  tailscaleSyncPeer: (peerId?: string) =>
    invokeCommand<TailscaleSyncPeersResult>(
      "tailscale_sync_peer",
      peerId ? { peerId } : {},
    ),
};
