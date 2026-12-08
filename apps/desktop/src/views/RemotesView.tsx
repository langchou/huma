import { useCallback, useEffect, useRef, useState, type KeyboardEvent as ReactKeyboardEvent } from "react";
import {
  IconAlert,
  IconBranch,
  IconCheck,
  IconChevronDown,
  IconChevronRight,
  IconChevronUp,
  IconCloudDownload,
  IconCloudflare,
  IconFolder,
  IconGoogleDrive,
  IconLocalFolderColor,
  IconLock,
  IconMoreHorizontal,
  IconOssCloud,
  IconPlus,
  IconRclone,
  IconS3Bucket,
  IconSliders,
  IconSync,
  IconWebDavNas,
  IconX,
} from "../components/Icons.tsx";
import "../styles/manage-spotify.css";
import {
  buildGdriveRemoteUrl,
  parseGdriveRemoteUrl,
  parseGoogleOAuthClientJson,
} from "../lib/gdrive.ts";
import { formatRelativeTime, type TranslationBundle } from "../lib/i18n.ts";
import { formatIpcError, humaApi, stripAnsi, subscribeEvent } from "../lib/ipc.ts";
import {
  buildHumanQuotaBreakdownItems,
  computePullProgressPercent,
  DEFAULT_GDRIVE_FREE_QUOTA_POLICY,
  DEFAULT_R2_FREE_QUOTA_POLICY,
  draftToQuotaPolicy,
  fetchRemoteQuotaCached,
  formatOverviewPullStripText,
  formatPullStageLabel,
  formatQuotaBytes,
  getCachedRemoteQuota,
  getCachedRemoteQuotasSnapshot,
  getQuotaMeterSummary,
  invalidateCachedRemoteQuota,
  isGdriveRemote,
  isQuotaSupportedRemote,
  isR2Remote,
  isRemoteQuotaCacheFresh,
  quotaPolicyToDraft,
  resolveGoogleDriveCapacity,
  supportsModeAMaintenance,
  type QuotaEditorDraft,
} from "../lib/quota-helpers.ts";
import type {
  ConfiguredRemote,
  DaemonStatusReport,
  EncTier,
  HydrationMode,
  Locale,
  PullProgressReport,
  RemoteKind,
  RemoteProvider,
  RemoteQuotaPolicy,
  RemoteQuotaPreset,
  RemoteQuotaReport,
  ToolAvailability,
  UploadProgressReport,
  UpsertRemoteRequest,
} from "../lib/types.ts";

interface RemotesViewProps {
  embedded?: boolean;
  remotes: ConfiguredRemote[];
  tools: ToolAvailability | null;
  daemon?: DaemonStatusReport | null;
  syncingRemoteName?: string | null;
  pullingRemoteName?: string | null;
  cachedQuotas?: Record<string, RemoteQuotaReport>;
  locale: Locale;
  tr: TranslationBundle;
  onRefreshRemotes: () => Promise<void>;
  onSyncRemote: (remoteName: string) => Promise<void>;
  onPullRemote?: (remoteName: string) => Promise<void>;
  onQuotaUpdated?: (remoteName: string, report: RemoteQuotaReport) => void;
  onNotify: (msg: string, tone?: "info" | "success" | "error") => void;
}

type WizardProviderCardId =
  | "cloudflare-r2"
  | "gdrive"
  | "s3"
  | "oss"
  | "webdav"
  | "local-folder"
  | "rclone";

const WIZARD_PROVIDER_CARDS: readonly WizardProviderCardId[] = [
  "cloudflare-r2",
  "gdrive",
  "s3",
  "oss",
  "webdav",
  "local-folder",
  "rclone",
];

function renderProviderIcon(pid: RemoteProvider | WizardProviderCardId, size = 17) {
  switch (pid) {
    case "cloudflare-r2":
    case "r2":
    case "cf-r2":
      return <IconCloudflare size={size + 1} />;
    case "gdrive":
      return <IconGoogleDrive size={size} />;
    case "s3":
      return <IconS3Bucket size={size} />;
    case "oss":
      return <IconOssCloud size={size} />;
    case "webdav":
      return <IconWebDavNas size={size} />;
    case "local-folder":
      return <IconLocalFolderColor size={size} />;
    case "rclone":
      return <IconRclone size={size} />;
    case "git-remote":
      return <IconBranch size={Math.max(12, size - 2)} />;
  }
}

function defaultFreePresetForRemote(
  remote: Pick<ConfiguredRemote, "kind" | "providerHint" | "url" | "quota">,
  report?: RemoteQuotaReport | null,
): "gdrive-free" | "r2-free" | false {
  if (isGdriveRemote(remote)) {
    const cap = resolveGoogleDriveCapacity(report);
    if (cap.isFreeTier || remote.quota?.preset === "gdrive-free") {
      return cap.unlimited || (cap.totalBytes !== null && !cap.isFreeTier) ? false : "gdrive-free";
    }
    return false;
  }
  if (isR2Remote(remote)) return "r2-free";
  return false;
}

function defaultRemoteNameForProvider(
  existingRemotes: ReadonlyArray<ConfiguredRemote>,
  provider: RemoteProvider,
): string {
  const taken = new Set(existingRemotes.map((r) => r.name));
  if (!taken.has("origin")) return "origin";
  const base =
    provider === "gdrive"
      ? "gdrive"
      : provider === "cf-r2" || provider === "r2"
        ? "r2"
        : provider === "oss"
          ? "oss"
          : "remote";
  if (!taken.has(base)) return base;
  let idx = 2;
  while (taken.has(`${base}-${idx}`)) idx += 1;
  return `${base}-${idx}`;
}

export interface WizardFormState {
  mode: "add" | "edit";
  provider: RemoteProvider;
  name: string;
  bucket: string;
  prefix: string;
  accountId: string;
  accessKeyId: string;
  secretAccessKey: string;
  sessionToken: string;
  endpoint: string;
  region: string;
  webdavUrl: string;
  webdavAuthMode: "basic" | "bearer";
  username: string;
  password: string;
  bearerToken: string;
  gdriveAuthMode: "oauth" | "manual";
  gdriveAppData: boolean;
  gdriveFolder: string;
  gdriveClientId: string;
  gdriveClientSecret: string;
  gdriveRefreshToken: string;
  gdriveAccessToken: string;
  gdriveRelogin: boolean;
  gitUrl: string;
  localPath: string;
  rcloneRemote: string;
  rclonePath: string;
  passphrase: string;
  clearEncryption: boolean;
  hydrationMode: HydrationMode;
  encTier: EncTier;
  setAsDefault: boolean;
  enableR2FreeQuota: boolean;
  enableGdriveFreeQuota: boolean;
  originalRemoteKind?: RemoteKind;
  originalProviderHint?: RemoteProvider;
  originalUrl?: string;
  originalRcloneRemoteName?: string;
  originalHadGdriveFreeQuota?: boolean;
}

export function emptyWizard(): WizardFormState {
  return {
    mode: "add",
    provider: "r2",
    name: "",
    bucket: "huma-storage",
    prefix: "",
    accountId: "",
    accessKeyId: "",
    secretAccessKey: "",
    sessionToken: "",
    endpoint: "",
    region: "auto",
    webdavUrl: "https://dav.example.com/huma",
    webdavAuthMode: "basic",
    username: "",
    password: "",
    bearerToken: "",
    gdriveAuthMode: "oauth",
    gdriveAppData: false,
    gdriveFolder: "HumaSync",
    gdriveClientId: "",
    gdriveClientSecret: "",
    gdriveRefreshToken: "",
    gdriveAccessToken: "",
    gdriveRelogin: false,
    gitUrl: "git@github.com:user/huma-sessions.git",
    localPath: "",
    rcloneRemote: "",
    rclonePath: "",
    passphrase: "",
    clearEncryption: false,
    hydrationMode: "on-demand",
    encTier: "e2ee-passphrase",
    setAsDefault: false,
    enableR2FreeQuota: true,
    enableGdriveFreeQuota: false,
  };
}

function parseBucketAndPrefix(url: string, schemePrefix: string): { bucket: string; prefix: string } {
  const rest = url.startsWith(schemePrefix) ? url.slice(schemePrefix.length) : url;
  const slash = rest.indexOf("/");
  if (slash === -1) return { bucket: rest, prefix: "" };
  return { bucket: rest.slice(0, slash), prefix: rest.slice(slash + 1) };
}

export function wizardFromRemote(remote: ConfiguredRemote): WizardFormState {
  const base = emptyWizard();
  base.mode = "edit";
  base.provider = remote.providerHint;
  base.name = remote.name;
  base.endpoint = remote.endpoint ?? "";
  base.region = remote.region ?? (remote.providerHint === "r2" ? "auto" : "us-east-1");
  base.accountId = remote.accountId ?? "";
  base.hydrationMode = remote.hydrationMode ?? "on-demand";
  base.encTier =
    remote.encTier ?? (remote.hasEncryptionPassphrase ? "e2ee-passphrase" : "none");
  base.setAsDefault = remote.isDefault;
  base.enableR2FreeQuota = remote.quota?.preset === "r2-free";
  base.enableGdriveFreeQuota = remote.quota?.preset === "gdrive-free";
  base.originalRemoteKind = remote.kind;
  base.originalProviderHint = remote.providerHint;
  base.originalUrl = remote.url;
  base.originalHadGdriveFreeQuota = remote.quota?.preset === "gdrive-free";

  if (remote.providerHint === "r2") {
    const parsed = parseBucketAndPrefix(remote.url, "r2://");
    base.bucket = parsed.bucket;
    base.prefix = parsed.prefix;
  } else if (remote.providerHint === "cf-r2") {
    const parsed = parseBucketAndPrefix(remote.url, "cf-r2://");
    base.bucket = parsed.bucket;
    base.prefix = parsed.prefix;
  } else if (isGdriveRemote(remote)) {
    const rcloneMatch = /^rclone:\/\/([^/:]+)(?:[:/]+(.*))?$/i.exec(remote.url);
    const parsed = parseGdriveRemoteUrl(rcloneMatch ? (rcloneMatch[2] ?? "") : remote.url);
    base.provider = "gdrive";
    base.gdriveAppData = parsed.appData;
    base.gdriveFolder = parsed.folder;
    base.gdriveAuthMode = "oauth";
    // Never force browser OAuth re-authorization on edit unless user explicitly opts in
    base.gdriveRelogin = false;
    if (rcloneMatch) {
      base.originalRcloneRemoteName = rcloneMatch[1];
    }
  } else if (remote.providerHint === "s3") {
    const parsed = parseBucketAndPrefix(remote.url, "s3://");
    base.bucket = parsed.bucket;
    base.prefix = parsed.prefix;
  } else if (remote.providerHint === "oss" || remote.kind === "oss") {
    const parsed = parseBucketAndPrefix(remote.url, "oss://");
    base.provider = "oss";
    base.bucket = parsed.bucket;
    base.prefix = parsed.prefix;
  } else if (remote.providerHint === "webdav") {
    base.webdavUrl = remote.url
      .replace(/^webdavs:\/\//i, "https://")
      .replace(/^webdav:\/\//i, "http://");
  } else if (remote.providerHint === "git-remote") {
    base.gitUrl = remote.url;
  } else if (remote.providerHint === "local-folder") {
    base.localPath = remote.url.replace(/^file:\/\//i, "");
  } else if (remote.providerHint === "rclone") {
    const parsed = parseBucketAndPrefix(remote.url, "rclone://");
    base.rcloneRemote = parsed.bucket;
    base.rclonePath = parsed.prefix;
  }
  return base;
}

export function buildRemoteUrl(form: WizardFormState): string {
  const cleanPrefix = form.prefix.trim().replace(/^\/+/, "");
  const suffix = cleanPrefix ? `/${cleanPrefix}` : "";

  switch (form.provider) {
    case "r2":
      return `r2://${form.bucket.trim() || "huma-storage"}${suffix}`;
    case "cf-r2":
      return `cf-r2://${form.bucket.trim() || "huma-storage"}${suffix}`;
    case "gdrive":
      return buildGdriveRemoteUrl(form.gdriveFolder, form.gdriveAppData);
    case "s3":
      return `s3://${form.bucket.trim() || "huma-bucket"}${suffix}`;
    case "oss":
      return `oss://${form.bucket.trim() || "huma-bucket"}${suffix}`;
    case "webdav": {
      const raw = form.webdavUrl.trim();
      if (/^https:\/\//i.test(raw)) return raw.replace(/^https:\/\//i, "webdavs://");
      if (/^http:\/\//i.test(raw)) return raw.replace(/^http:\/\//i, "webdav://");
      return raw || "webdavs://dav.example.com/huma";
    }
    case "git-remote":
      return form.gitUrl.trim();
    case "local-folder":
      return form.localPath.trim();
    case "rclone": {
      const remote = form.rcloneRemote.trim().replace(/\/+$/, "");
      const sub = form.rclonePath.trim().replace(/^\/+/, "");
      return `rclone://${remote}${sub ? `/${sub}` : ""}`;
    }
  }
}

export interface RemoteSavePlan {
  action: "mount_cloudflare_oauth" | "mount_google_drive_oauth" | "upsert_remote";
  provider: RemoteProvider;
  url: string;
}

/**
 * Resolves the exact backend IPC action, provider kind, and canonical URL when
 * saving a remote in Add or inline Edit mode.
 *
 * Crucially, editing an existing Google Drive remote (including 1-click
 * `rclone://huma-gdrive/...` remotes) saves settings directly via `upsert_remote`
 * while preserving its existing remote kind & URL scheme unless the user explicitly
 * opted into browser re-authorization (`gdriveRelogin === true`).
 */
export function resolveRemoteSavePlan(form: WizardFormState): RemoteSavePlan {
  if (form.provider === "cf-r2" && form.mode === "add") {
    return {
      action: "mount_cloudflare_oauth",
      provider: "cf-r2",
      url: buildRemoteUrl(form),
    };
  }

  if (form.provider === "gdrive" && form.gdriveAuthMode === "oauth") {
    const shouldRunBrowserOauth = form.mode === "add" || form.gdriveRelogin;
    if (shouldRunBrowserOauth) {
      return {
        action: "mount_google_drive_oauth",
        provider: "gdrive",
        url: buildGdriveRemoteUrl(form.gdriveFolder, form.gdriveAppData),
      };
    }

    const isExistingRcloneGdrive =
      form.originalRemoteKind === "rclone" ||
      form.originalProviderHint === "rclone" ||
      Boolean(form.originalRcloneRemoteName) ||
      /^rclone:\/\//i.test(form.originalUrl ?? "");

    if (isExistingRcloneGdrive) {
      const rcloneName = form.originalRcloneRemoteName || "huma-gdrive";
      const gdriveUrl = buildGdriveRemoteUrl(form.gdriveFolder, form.gdriveAppData);
      const subpath = gdriveUrl.replace(/^gdrive:\/\//i, "").replace(/^\/+/, "");
      return {
        action: "upsert_remote",
        provider: "rclone",
        url: subpath ? `rclone://${rcloneName}/${subpath}` : `rclone://${rcloneName}`,
      };
    }

    return {
      action: "upsert_remote",
      provider: "gdrive",
      url: buildGdriveRemoteUrl(form.gdriveFolder, form.gdriveAppData),
    };
  }

  return {
    action: "upsert_remote",
    provider: form.provider,
    url: buildRemoteUrl(form),
  };
}

export interface WizardAttemptGuard {
  beginAttempt: (isGdriveOauth: boolean) => number;
  isCurrentAttempt: (attemptId: number) => boolean;
  clearGdriveOauthAttempt: (attemptId: number) => void;
  cancelActiveAttempt: () => boolean;
  markMounted: (mounted: boolean) => void;
  isMounted: () => boolean;
}

export function createWizardAttemptGuard(
  onCancelGdriveOauth: () => void,
): WizardAttemptGuard {
  let mounted = true;
  let currentAttemptId = 0;
  let activeGdriveOauthAttemptId: number | null = null;

  return {
    beginAttempt(isGdriveOauth: boolean): number {
      if (activeGdriveOauthAttemptId !== null) {
        activeGdriveOauthAttemptId = null;
        onCancelGdriveOauth();
      }
      const nextId = ++currentAttemptId;
      activeGdriveOauthAttemptId = isGdriveOauth ? nextId : null;
      return nextId;
    },
    isCurrentAttempt(attemptId: number): boolean {
      return mounted && currentAttemptId === attemptId;
    },
    clearGdriveOauthAttempt(attemptId: number): void {
      if (activeGdriveOauthAttemptId === attemptId) {
        activeGdriveOauthAttemptId = null;
      }
    },
    cancelActiveAttempt(): boolean {
      currentAttemptId += 1;
      if (activeGdriveOauthAttemptId !== null) {
        activeGdriveOauthAttemptId = null;
        onCancelGdriveOauth();
        return true;
      }
      return false;
    },
    markMounted(nextMounted: boolean): void {
      mounted = nextMounted;
      if (!nextMounted) {
        currentAttemptId += 1;
        if (activeGdriveOauthAttemptId !== null) {
          activeGdriveOauthAttemptId = null;
          onCancelGdriveOauth();
        }
      }
    },
    isMounted(): boolean {
      return mounted;
    },
  };
}

export function RemotesView({
  embedded = false,
  remotes,
  tools,
  daemon = null,
  syncingRemoteName = null,
  pullingRemoteName = null,
  cachedQuotas,
  locale,
  tr,
  onRefreshRemotes,
  onSyncRemote,
  onPullRemote,
  onQuotaUpdated,
  onNotify,
}: RemotesViewProps) {
  const [wizardOpen, setWizardOpen] = useState(false);
  const [editingRemoteName, setEditingRemoteName] = useState<string | null>(null);
  const [localPullingRemote, setLocalPullingRemote] = useState<string | null>(null);
  const [form, setForm] = useState<WizardFormState>(() => emptyWizard());
  const [saving, setSaving] = useState(false);
  const [wizardError, setWizardError] = useState<string | null>(null);
  const [advancedGdriveOpen, setAdvancedGdriveOpen] = useState(false);
  const [gdriveJsonOpen, setGdriveJsonOpen] = useState(false);
  const [gdriveJsonText, setGdriveJsonText] = useState("");
  const [gdriveJsonStatus, setGdriveJsonStatus] = useState<{
    state: "idle" | "parsed" | "invalid";
    hasSecret?: boolean;
  }>({ state: "idle" });
  const [testingName, setTestingName] = useState<string | null>(null);
  const [busyRemote, setBusyRemote] = useState<string | null>(null);
  const [openMenuRemote, setOpenMenuRemote] = useState<string | null>(null);
  const [confirmAction, setConfirmAction] = useState<{
    kind: "clear-creds" | "remove";
    remote: ConfiguredRemote;
  } | null>(null);
  const openMenuWrapRef = useRef<HTMLDivElement | null>(null);
  const isZh = locale === "zh-CN";

  useEffect(() => {
    if (!openMenuRemote) return;
    const onPointerDown = (e: MouseEvent) => {
      if (openMenuWrapRef.current && !openMenuWrapRef.current.contains(e.target as Node)) {
        setOpenMenuRemote(null);
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        setOpenMenuRemote(null);
      }
    };
    document.addEventListener("mousedown", onPointerDown);
    window.addEventListener("keydown", onKeyDown);
    return () => {
      document.removeEventListener("mousedown", onPointerDown);
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [openMenuRemote]);

  useEffect(() => {
    if (!confirmAction) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape" && busyRemote !== confirmAction.remote.name) {
        setConfirmAction(null);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [confirmAction, busyRemote]);

  const handleOverflowMenuKeyDown = (e: ReactKeyboardEvent<HTMLDivElement>) => {
    if (e.key === "Escape") {
      e.stopPropagation();
      setOpenMenuRemote(null);
      return;
    }
    if (e.key !== "ArrowDown" && e.key !== "ArrowUp") return;
    const items = Array.from(
      e.currentTarget.querySelectorAll<HTMLButtonElement>('[role="menuitem"]:not(:disabled)'),
    );
    if (items.length === 0) return;
    e.preventDefault();
    const cur = items.indexOf(document.activeElement as HTMLButtonElement);
    const delta = e.key === "ArrowDown" ? 1 : -1;
    const nextIdx = cur === -1 ? (delta > 0 ? 0 : items.length - 1) : (cur + delta + items.length) % items.length;
    items[nextIdx]?.focus();
  };

  // Per-remote storage quota & one-click cloud storage optimization drawer state
  const [quotas, setQuotas] = useState<Record<string, RemoteQuotaReport>>(() => ({
    ...getCachedRemoteQuotasSnapshot(),
    ...(cachedQuotas ?? {}),
  }));
  const [loadingQuotas, setLoadingQuotas] = useState<Record<string, boolean>>({});
  const [quotaErrors, setQuotaErrors] = useState<Record<string, string | null>>({});
  const [dismissedErrors, setDismissedErrors] = useState<Record<string, boolean>>({});
  const [expandedQuotaRemote, setExpandedQuotaRemote] = useState<string | null>(null);
  const [drafts, setDrafts] = useState<Record<string, QuotaEditorDraft>>({});
  const [savingQuotaRemote, setSavingQuotaRemote] = useState<string | null>(null);
  const [optimizeBusyRemote, setOptimizeBusyRemote] = useState<string | null>(null);
  const [optimizeResults, setOptimizeResults] = useState<Record<string, string>>({});
  const requestedQuotasRef = useRef<Set<string>>(new Set());
  const remotesRef = useRef<ConfiguredRemote[]>(remotes);
  const prevLastUploadAtRef = useRef<string | null | undefined>(undefined);
  const attemptGuardRef = useRef<WizardAttemptGuard | null>(null);
  if (attemptGuardRef.current === null) {
    attemptGuardRef.current = createWizardAttemptGuard(() => {
      void humaApi.cancelGoogleDriveOauth().catch(() => {});
    });
  }
  remotesRef.current = remotes;

  useEffect(() => {
    const guard = attemptGuardRef.current;
    guard?.markMounted(true);
    return () => {
      guard?.markMounted(false);
    };
  }, []);

  // Mirror lifted cache updates from App (e.g., post-sync force refresh) immediately
  useEffect(() => {
    if (!cachedQuotas) return;
    setQuotas((prev) => {
      let changed = false;
      const next = { ...prev };
      for (const [name, report] of Object.entries(cachedQuotas)) {
        if (prev[name] !== report) {
          next[name] = report;
          changed = true;
        }
      }
      return changed ? next : prev;
    });
  }, [cachedQuotas]);

  const loadQuota = useCallback(
    async (remoteName: string, options?: { forceRefresh?: boolean }) => {
      const forceRefresh = Boolean(options?.forceRefresh);
      setLoadingQuotas((prev) => ({ ...prev, [remoteName]: true }));
      setQuotaErrors((prev) => ({ ...prev, [remoteName]: null }));
      try {
        const { report } = await fetchRemoteQuotaCached(
          remoteName,
          (name, opts) => humaApi.getRemoteQuota(name, opts),
          { forceRefresh },
        );
        setQuotas((prev) => ({ ...prev, [remoteName]: report }));
        onQuotaUpdated?.(remoteName, report);
      } catch (err) {
        setQuotaErrors((prev) => ({ ...prev, [remoteName]: formatIpcError(err) }));
      } finally {
        setLoadingQuotas((prev) => ({ ...prev, [remoteName]: false }));
      }
    },
    [onQuotaUpdated],
  );

  // Hydrate immediately from 5-minute quota cache; only fetch missing or stale entries
  useEffect(() => {
    const activeNames = new Set(remotes.map((r) => r.name));
    for (const seen of requestedQuotasRef.current) {
      if (!activeNames.has(seen)) {
        requestedQuotasRef.current.delete(seen);
      }
    }
    for (const remote of remotes) {
      if (!isQuotaSupportedRemote(remote)) continue;
      const cached = getCachedRemoteQuota(remote.name);
      if (cached && isRemoteQuotaCacheFresh(remote.name)) {
        setQuotas((prev) =>
          prev[remote.name] === cached.report ? prev : { ...prev, [remote.name]: cached.report },
        );
        requestedQuotasRef.current.add(remote.name);
        continue;
      }
      if (requestedQuotasRef.current.has(remote.name)) continue;
      requestedQuotasRef.current.add(remote.name);
      if (cached) {
        // Keep stale values visible while silently refreshing in the background
        setQuotas((prev) =>
          prev[remote.name] ? prev : { ...prev, [remote.name]: cached.report },
        );
      }
      void loadQuota(remote.name, { forceRefresh: false });
    }
  }, [remotes, loadQuota]);

  // Subscribe to backend `quota:invalidated` events so RemotesView updates automatically after uploads
  useEffect(() => {
    let active = true;
    let unlisten: (() => void) | null = null;
    void subscribeEvent("quota:invalidated", (payload) => {
      if (!active) return;
      const targetName = payload?.remoteName?.trim() || null;
      if (targetName) {
        invalidateCachedRemoteQuota(targetName);
        const match = remotesRef.current.find(
          (r) => r.name === targetName && isQuotaSupportedRemote(r),
        );
        if (match) {
          void loadQuota(match.name, { forceRefresh: true });
        }
        return;
      }
      invalidateCachedRemoteQuota();
      for (const r of remotesRef.current) {
        if (isQuotaSupportedRemote(r)) {
          void loadQuota(r.name, { forceRefresh: true });
        }
      }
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
  }, [loadQuota]);

  // Also refresh cached quota whenever `daemon.state.lastUploadAt` advances after mount
  useEffect(() => {
    const nextUploadAt = daemon?.state?.lastUploadAt ?? null;
    if (prevLastUploadAtRef.current === undefined) {
      prevLastUploadAtRef.current = nextUploadAt;
      return;
    }
    if (nextUploadAt && nextUploadAt !== prevLastUploadAtRef.current) {
      prevLastUploadAtRef.current = nextUploadAt;
      const targetName =
        daemon?.state?.lastSync?.remoteName ??
        daemon?.state?.remoteName ??
        remotesRef.current.find((r) => r.isDefault)?.name ??
        remotesRef.current[0]?.name ??
        null;
      if (targetName) {
        invalidateCachedRemoteQuota(targetName);
        const match = remotesRef.current.find(
          (r) => r.name === targetName && isQuotaSupportedRemote(r),
        );
        if (match) {
          void loadQuota(match.name, { forceRefresh: true });
        }
      }
    }
  }, [daemon?.state?.lastUploadAt, daemon?.state?.lastSync?.remoteName, daemon?.state?.remoteName, loadQuota]);

  const toggleQuotaDrawer = (remote: ConfiguredRemote) => {
    if (expandedQuotaRemote === remote.name) {
      setExpandedQuotaRemote(null);
      return;
    }
    if (editingRemoteName === remote.name) {
      cancelActiveWizardAttempt();
      setWizardError(null);
      setEditingRemoteName(null);
    }
    const existingReport = quotas[remote.name];
    setDrafts((prev) => ({
      ...prev,
      [remote.name]: quotaPolicyToDraft(
        existingReport?.policy ?? remote.quota,
        defaultFreePresetForRemote(remote, existingReport),
      ),
    }));
    setExpandedQuotaRemote(remote.name);
    if (!existingReport && !loadingQuotas[remote.name]) {
      void loadQuota(remote.name);
    }
  };

  const updateDraft = (remote: ConfiguredRemote, patch: Partial<QuotaEditorDraft>) => {
    setDrafts((prev) => {
      const base =
        prev[remote.name] ??
        quotaPolicyToDraft(
          quotas[remote.name]?.policy ?? remote.quota,
          defaultFreePresetForRemote(remote, quotas[remote.name]),
        );
      return {
        ...prev,
        [remote.name]: { ...base, ...patch },
      };
    });
  };

  const handleSaveQuotaPolicy = async (remote: ConfiguredRemote) => {
    const draft =
      drafts[remote.name] ??
      quotaPolicyToDraft(
        quotas[remote.name]?.policy ?? remote.quota,
        defaultFreePresetForRemote(remote, quotas[remote.name]),
      );
    const policy = draftToQuotaPolicy(draft);
    setSavingQuotaRemote(remote.name);
    try {
      const saved = await humaApi.setRemoteQuota(remote.name, policy);
      setDrafts((prev) => ({
        ...prev,
        [remote.name]: quotaPolicyToDraft(
          saved,
          defaultFreePresetForRemote(remote, quotas[remote.name]),
        ),
      }));
      await onRefreshRemotes();
      await loadQuota(remote.name, { forceRefresh: true });
      onNotify(tr.quota.savedToast(remote.name), "success");
    } catch (err) {
      onNotify(formatIpcError(err), "error");
    } finally {
      setSavingQuotaRemote(null);
    }
  };

  const handleOptimizeRemote = async (remote: ConfiguredRemote) => {
    setOptimizeBusyRemote(remote.name);
    try {
      const compactRes = await humaApi.compactRemote({
        remoteName: remote.name,
        dryRun: false,
      });
      const gcRes = await humaApi.gcRemote({
        remoteName: remote.name,
        dryRun: false,
        graceDays: 7,
        pruneOldWals: true,
        pruneOrphanChunks: true,
      });
      invalidateCachedRemoteQuota(remote.name);
      await loadQuota(remote.name, { forceRefresh: true });

      const message =
        gcRes.bytesReclaimed > 0
          ? tr.maintenance.optimizeFreedResult(formatQuotaBytes(gcRes.bytesReclaimed))
          : compactRes.walSegmentsCompacted > 0
            ? tr.maintenance.optimizeConsolidatedResult
            : tr.maintenance.optimizeAlreadyClean;

      setOptimizeResults((prev) => ({ ...prev, [remote.name]: message }));
      onNotify(message, "success");
    } catch (err) {
      onNotify(formatIpcError(err), "error");
    } finally {
      setOptimizeBusyRemote(null);
    }
  };

  const resetGdriveJsonHelper = (open = true) => {
    setGdriveJsonOpen(open);
    setGdriveJsonText("");
    setGdriveJsonStatus({ state: "idle" });
  };

  const handleGdriveJsonChange = (raw: string) => {
    setGdriveJsonText(raw);
    setWizardError(null);
    if (!raw.trim()) {
      setGdriveJsonStatus({ state: "idle" });
      return;
    }
    const parsed = parseGoogleOAuthClientJson(raw);
    if (parsed) {
      setForm((prev) => ({
        ...prev,
        gdriveClientId: parsed.clientId,
        gdriveClientSecret: parsed.clientSecret ?? "",
      }));
      setGdriveJsonStatus({
        state: "parsed",
        hasSecret: Boolean(parsed.clientSecret),
      });
    } else {
      setGdriveJsonStatus({ state: "invalid" });
    }
  };

  const handleToggleGdriveAppData = (nextAppData: boolean) => {
    setWizardError(null);
    setForm((prev) => {
      let nextFolder = prev.gdriveFolder;
      if (nextAppData && nextFolder.trim() === "HumaSync") {
        nextFolder = "";
      } else if (!nextAppData && !nextFolder.trim()) {
        nextFolder = "HumaSync";
      }
      return {
        ...prev,
        gdriveAppData: nextAppData,
        gdriveFolder: nextFolder,
      };
    });
  };

  const cancelActiveWizardAttempt = useCallback(() => {
    attemptGuardRef.current?.cancelActiveAttempt();
    setSaving(false);
  }, []);

  const closeWizard = () => {
    cancelActiveWizardAttempt();
    setWizardError(null);
    setWizardOpen(false);
    setEditingRemoteName(null);
  };

  const openAddWizard = useCallback(() => {
    cancelActiveWizardAttempt();
    const next = emptyWizard();
    next.name = defaultRemoteNameForProvider(remotesRef.current, next.provider);
    next.setAsDefault = remotesRef.current.length === 0;
    setForm(next);
    setWizardError(null);
    setAdvancedGdriveOpen(false);
    resetGdriveJsonHelper(false);
    setEditingRemoteName(null);
    setWizardOpen(true);
  }, [cancelActiveWizardAttempt]);

  useEffect(() => {
    const onOpenAdd = () => {
      if (wizardOpen) {
        closeWizard();
      } else {
        openAddWizard();
      }
    };
    window.addEventListener("huma:open-add-remote", onOpenAdd);
    return () => window.removeEventListener("huma:open-add-remote", onOpenAdd);
  }, [wizardOpen, closeWizard, openAddWizard]);

  const openEditWizard = (remote: ConfiguredRemote) => {
    if (remote.providerHint === "git-remote") return;
    if (editingRemoteName === remote.name) {
      closeWizard();
      return;
    }
    cancelActiveWizardAttempt();
    setWizardOpen(false);
    setExpandedQuotaRemote((prev) => (prev === remote.name ? null : prev));
    setForm(wizardFromRemote(remote));
    setWizardError(null);
    setAdvancedGdriveOpen(false);
    resetGdriveJsonHelper(false);
    setEditingRemoteName(remote.name);
  };

  const handlePickFolder = async () => {
    try {
      const res = await humaApi.pickDirectory({
        title: tr.remotes.localPath,
        defaultPath: form.localPath || undefined,
      });
      if (res.path) {
        setForm((prev) => ({ ...prev, localPath: res.path! }));
      }
    } catch (err) {
      onNotify(formatIpcError(err), "error");
    }
  };

  const handleSave = async (e: React.FormEvent) => {
    e.preventDefault();
    if (saving) return;
    const guard = attemptGuardRef.current;
    if (!guard) return;
    const remoteName = form.name.trim() || defaultRemoteNameForProvider(remotes, form.provider);
    const savePlan = resolveRemoteSavePlan(form);
    const isGdriveOauth = savePlan.action === "mount_google_drive_oauth";
    const shouldSetAsDefault = form.setAsDefault;
    const providerSnapshot = savePlan.provider;
    const attemptId = guard.beginAttempt(isGdriveOauth);
    setSaving(true);
    setWizardError(null);
    try {
      let successToast = tr.toasts.remoteSaved(remoteName);

      if (savePlan.action === "mount_cloudflare_oauth") {
        await humaApi.mountCloudflareOauth({
          bucket: form.bucket.trim() || "huma-storage",
          prefix: form.prefix.trim() || undefined,
          remoteName,
          passphrase: form.passphrase.trim() || undefined,
          pullAfter: false,
          quota: form.enableR2FreeQuota ? DEFAULT_R2_FREE_QUOTA_POLICY : undefined,
        });
        if (!guard.isCurrentAttempt(attemptId)) return;
      } else if (savePlan.action === "mount_google_drive_oauth") {
        const trimmedFolder = form.gdriveFolder.trim();
        const res = await humaApi.mountGoogleDriveOauth({
          remoteName,
          folder: form.gdriveAppData
            ? trimmedFolder || undefined
            : trimmedFolder || "HumaSync",
          appData: form.gdriveAppData,
          clientId: form.gdriveClientId.trim() || undefined,
          clientSecret: form.gdriveClientSecret.trim() || undefined,
          relogin: form.mode === "edit" ? form.gdriveRelogin : undefined,
          passphrase:
            !form.clearEncryption && form.passphrase.trim()
              ? form.passphrase.trim()
              : undefined,
          applyFreeTierCap: form.enableGdriveFreeQuota
            ? true
            : form.mode === "edit"
              ? false
              : undefined,
        });
        guard.clearGdriveOauthAttempt(attemptId);
        if (!guard.isCurrentAttempt(attemptId)) return;
        if (shouldSetAsDefault && !res.remote?.isDefault) {
          await humaApi.setDefaultRemote(remoteName);
          if (!guard.isCurrentAttempt(attemptId)) return;
        }
        const cleanMsg = stripAnsi(res.message || "").trim();
        if (cleanMsg) {
          successToast = cleanMsg;
        }
      } else {
        const computedEndpoint =
          savePlan.provider === "r2"
            ? form.endpoint.trim() ||
              (form.accountId.trim()
                ? `https://${form.accountId.trim()}.r2.cloudflarestorage.com`
                : undefined)
            : form.endpoint.trim() || undefined;

        const resolvedEncTier: EncTier = form.clearEncryption
          ? "none"
          : form.passphrase.trim()
            ? "e2ee-passphrase"
            : form.mode === "edit" && form.encTier !== "none"
              ? form.encTier
              : "none";

        const resolvedQuota =
          form.mode === "add" &&
          (savePlan.provider === "r2" || savePlan.provider === "cf-r2") &&
          form.enableR2FreeQuota
            ? DEFAULT_R2_FREE_QUOTA_POLICY
            : form.provider === "gdrive"
              ? form.enableGdriveFreeQuota
                ? DEFAULT_GDRIVE_FREE_QUOTA_POLICY
                : form.mode === "edit" && form.originalHadGdriveFreeQuota
                  ? ({ preset: "unlimited", maxBytes: null } satisfies RemoteQuotaPolicy)
                  : undefined
              : undefined;

        const req: UpsertRemoteRequest = {
          name: remoteName,
          mode: form.mode,
          provider: savePlan.provider,
          url: savePlan.url,
          setAsDefault: form.setAsDefault,
          endpoint: computedEndpoint,
          region:
            savePlan.provider === "s3" || savePlan.provider === "r2" || savePlan.provider === "oss"
              ? form.region.trim() || undefined
              : undefined,
          accountId: savePlan.provider === "r2" ? form.accountId.trim() || undefined : undefined,
          accessKeyId:
            savePlan.provider === "r2" || savePlan.provider === "s3" || savePlan.provider === "oss"
              ? form.accessKeyId.trim() || undefined
              : undefined,
          secretAccessKey:
            savePlan.provider === "r2" || savePlan.provider === "s3" || savePlan.provider === "oss"
              ? form.secretAccessKey.trim() || undefined
              : undefined,
          sessionToken:
            savePlan.provider === "s3" ? form.sessionToken.trim() || undefined : undefined,
          username:
            savePlan.provider === "webdav" && form.webdavAuthMode === "basic"
              ? form.username.trim() || undefined
              : undefined,
          password:
            savePlan.provider === "webdav" && form.webdavAuthMode === "basic"
              ? form.password.trim() || undefined
              : undefined,
          bearerToken:
            savePlan.provider === "webdav" && form.webdavAuthMode === "bearer"
              ? form.bearerToken.trim() || undefined
              : undefined,
          clientId:
            form.provider === "gdrive" ? form.gdriveClientId.trim() || undefined : undefined,
          clientSecret:
            form.provider === "gdrive" ? form.gdriveClientSecret.trim() || undefined : undefined,
          refreshToken:
            form.provider === "gdrive" ? form.gdriveRefreshToken.trim() || undefined : undefined,
          accessToken:
            form.provider === "gdrive" ? form.gdriveAccessToken.trim() || undefined : undefined,
          encryptionPassphrase:
            savePlan.provider !== "git-remote" && !form.clearEncryption
              ? form.passphrase.trim() || undefined
              : undefined,
          clearEncryption: form.clearEncryption || undefined,
          hydrationMode: form.hydrationMode,
          encTier: resolvedEncTier,
          initLocalBareRepo: savePlan.provider === "local-folder" ? true : undefined,
          quota: resolvedQuota,
        };
        await humaApi.upsertRemote(req);
        if (!guard.isCurrentAttempt(attemptId)) return;
      }

      await onRefreshRemotes();
      if (!guard.isCurrentAttempt(attemptId)) return;
      if (
        providerSnapshot === "r2" ||
        providerSnapshot === "cf-r2" ||
        providerSnapshot === "gdrive" ||
        providerSnapshot === "s3" ||
        providerSnapshot === "oss" ||
        providerSnapshot === "webdav" ||
        providerSnapshot === "local-folder" ||
        providerSnapshot === "rclone"
      ) {
        requestedQuotasRef.current.add(remoteName);
        void loadQuota(remoteName, { forceRefresh: true });
      }
      setWizardOpen(false);
      setEditingRemoteName(null);
      onNotify(successToast, "success");
    } catch (err) {
      guard.clearGdriveOauthAttempt(attemptId);
      const errCode =
        typeof err === "object" && err !== null && "code" in err
          ? String((err as { code?: unknown }).code ?? "")
          : "";
      if (!guard.isCurrentAttempt(attemptId) || errCode === "GDRIVE_OAUTH_CANCELLED") {
        return;
      }
      const cleanErr = formatIpcError(err);
      setWizardError(cleanErr);
      onNotify(cleanErr, "error");
    } finally {
      guard.clearGdriveOauthAttempt(attemptId);
      if (guard.isCurrentAttempt(attemptId)) {
        setSaving(false);
      }
    }
  };

  const handleTest = async (name: string) => {
    setTestingName(name);
    try {
      const res = await humaApi.verifyRemote(name);
      if (res.ok) {
        onNotify(
          res.message ? `${tr.toasts.remoteVerifyOk(name)} (${res.message})` : tr.toasts.remoteVerifyOk(name),
          "success",
        );
      } else {
        onNotify(res.message || `Verify failed for ${name}`, "error");
      }
    } catch (err) {
      onNotify(formatIpcError(err), "error");
    } finally {
      setTestingName(null);
    }
  };

  const handleSetDefault = async (name: string) => {
    setBusyRemote(name);
    try {
      await humaApi.setDefaultRemote(name);
      await onRefreshRemotes();
      onNotify(tr.toasts.remoteDefault(name), "success");
    } catch (err) {
      onNotify(formatIpcError(err), "error");
    } finally {
      setBusyRemote(null);
    }
  };

  const handleClearCreds = async (name: string) => {
    setBusyRemote(name);
    try {
      await humaApi.clearRemoteCredentials(name);
      await onRefreshRemotes();
      onNotify(tr.toasts.remoteCredsCleared(name), "info");
    } catch (err) {
      onNotify(formatIpcError(err), "error");
    } finally {
      setBusyRemote(null);
    }
  };

  const handlePullThis = async (name: string) => {
    if (onPullRemote) {
      await onPullRemote(name);
      return;
    }
    setLocalPullingRemote(name);
    onNotify(tr.toasts.pullStarted(name), "info");
    try {
      const res = await humaApi.gitPull({ remoteName: name, autoMerge: true });
      const sessions = res.pulledSessions ?? res.snapshotsIndexed ?? 0;
      const turns = res.pulledTurns ?? res.turnsIndexed ?? 0;
      if (sessions > 0 || turns > 0) {
        onNotify(tr.toasts.pullRemoteDone(name, sessions, turns), "success");
      } else if (res.pulled || res.updated) {
        onNotify(tr.toasts.pulled, "success");
      } else {
        onNotify(tr.toasts.pullRemoteUpToDate(name), "info");
      }
      await onRefreshRemotes();
    } catch (err) {
      onNotify(formatIpcError(err), "error");
    } finally {
      setLocalPullingRemote(null);
    }
  };

  const handleRemove = async (name: string) => {
    setBusyRemote(name);
    try {
      await humaApi.removeRemote(name);
      if (editingRemoteName === name) {
        setEditingRemoteName(null);
      }
      invalidateCachedRemoteQuota(name);
      await onRefreshRemotes();
      onNotify(tr.toasts.remoteRemoved(name), "info");
    } catch (err) {
      onNotify(formatIpcError(err), "error");
    } finally {
      setBusyRemote(null);
    }
  };

  const handleConfirmDestructiveAction = async () => {
    if (!confirmAction) return;
    const target = confirmAction;
    if (busyRemote === target.remote.name) return;
    if (target.kind === "clear-creds") {
      await handleClearCreds(target.remote.name);
    } else {
      await handleRemove(target.remote.name);
    }
    setConfirmAction(null);
  };

  const currentSavePlan = resolveRemoteSavePlan(form);
  const isGdriveOauthFlow = currentSavePlan.action === "mount_google_drive_oauth";

  const renderRemoteFormBody = (isInlineEdit: boolean) => (
    <>
      {/* Dynamic Form Fields per Provider */}
      <div className="form-grid">
        {!isInlineEdit && (
          <label
            className={`field ${
              form.provider === "gdrive" && form.gdriveAppData ? "span-2" : ""
            }`}
          >
            <span className="field-label">{tr.remotes.remoteName}</span>
            <input
              className="input mono"
              value={form.name}
              disabled={form.mode === "edit"}
              onChange={(e) => {
                setWizardError(null);
                setForm((p) => ({ ...p, name: e.target.value }));
              }}
              placeholder="origin"
              required={form.provider !== "gdrive" && form.provider !== "cf-r2"}
            />
          </label>
        )}

        {form.provider === "gdrive" && (
          <>
            {!form.gdriveAppData && (
              <label className={`field ${isInlineEdit ? "span-2" : ""}`}>
                <span className="field-label">{tr.remotes.gdriveFolderLabel}</span>
                <input
                  className="input mono"
                  value={form.gdriveFolder}
                  onChange={(e) => {
                    setWizardError(null);
                    setForm((p) => ({ ...p, gdriveFolder: e.target.value }));
                  }}
                  placeholder="HumaSync"
                />
              </label>
            )}

            <div className="span-2 gdrive-controls-row">
              <div className="gdrive-control-group">
                <span className="field-label">{tr.remotes.gdriveStorageModeLabel}</span>
                <div
                  className="segmented chrome"
                  role="group"
                  aria-label={tr.remotes.gdriveStorageModeLabel}
                >
                  <button
                    type="button"
                    className={`seg-btn ${!form.gdriveAppData ? "active" : ""}`}
                    onClick={() => handleToggleGdriveAppData(false)}
                  >
                    {tr.remotes.gdriveStorageMyDrive}
                  </button>
                  <button
                    type="button"
                    className={`seg-btn ${form.gdriveAppData ? "active" : ""}`}
                    onClick={() => handleToggleGdriveAppData(true)}
                  >
                    {tr.remotes.gdriveStorageAppData}
                  </button>
                </div>
              </div>

              <code className="mono gdrive-url-code selectable">{currentSavePlan.url}</code>
            </div>

            {form.mode === "edit" && form.gdriveAuthMode === "oauth" ? (
              <div className="span-2 wizard-quota-opt">
                <label className="checkbox-row">
                  <input
                    type="checkbox"
                    checked={form.gdriveRelogin}
                    onChange={(e) =>
                      setForm((p) => ({ ...p, gdriveRelogin: e.target.checked }))
                    }
                  />
                  <span>{tr.remotes.gdriveReloginInlineCheck}</span>
                </label>
              </div>
            ) : tools === null || tools.rclone || tools.gdriveOauthReady ? (
              <div className="span-2 gdrive-status-hint">
                <IconGoogleDrive size={14} />
                <span>{tr.remotes.gdriveSimpleReadyHint}</span>
              </div>
            ) : (
              <div className="span-2 notice-box notice-neutral">
                <IconAlert size={14} />
                <span>{tr.remotes.gdriveSimpleInstallHint}</span>
              </div>
            )}
          </>
        )}

        {(form.provider === "r2" || form.provider === "cf-r2") && (
          <>
            <label className={`field ${isInlineEdit ? "span-2" : ""}`}>
              <span className="field-label">{tr.remotes.bucket}</span>
              <input
                className="input mono"
                value={form.bucket}
                onChange={(e) => setForm((p) => ({ ...p, bucket: e.target.value }))}
                placeholder="huma-storage"
                required
              />
            </label>

            <div className="span-2 gdrive-controls-row">
              <div className="gdrive-control-group">
                <span className="field-label">{tr.remotes.authMode}</span>
                <div
                  className="segmented chrome"
                  role="tablist"
                  aria-label={tr.remotes.authMode}
                >
                  <button
                    type="button"
                    role="tab"
                    aria-selected={form.provider === "cf-r2"}
                    className={`seg-btn ${form.provider === "cf-r2" ? "active" : ""}`}
                    onClick={() => {
                      setWizardError(null);
                      setForm((p) => ({ ...p, provider: "cf-r2", region: "auto" }));
                    }}
                  >
                    {tr.remotes.r2ModeOauth}
                  </button>
                  <button
                    type="button"
                    role="tab"
                    aria-selected={form.provider === "r2"}
                    className={`seg-btn ${form.provider === "r2" ? "active" : ""}`}
                    onClick={() => {
                      setWizardError(null);
                      setForm((p) => ({ ...p, provider: "r2", region: "auto" }));
                    }}
                  >
                    {tr.remotes.r2ModeApiKey}
                  </button>
                </div>
              </div>

              <code className="mono gdrive-url-code selectable">
                {buildRemoteUrl(form)}
              </code>
            </div>

            {form.provider === "cf-r2" ? (
              <>
                <label className="field span-2">
                  <span className="field-label">{tr.remotes.prefix}</span>
                  <input
                    className="input mono"
                    value={form.prefix}
                    onChange={(e) => setForm((p) => ({ ...p, prefix: e.target.value }))}
                    placeholder="main"
                  />
                </label>
                <div className="span-2 gdrive-status-hint">
                  <IconCloudflare size={15} />
                  <span>{tr.remotes.oauthHint}</span>
                </div>
              </>
            ) : (
              <>
                <div className="span-2 gdrive-status-hint">
                  <IconCloudflare size={15} />
                  <span>{tr.remotes.r2PureRustHint}</span>
                </div>
                <label className="field">
                  <span className="field-label">{tr.remotes.prefix}</span>
                  <input
                    className="input mono"
                    value={form.prefix}
                    onChange={(e) => setForm((p) => ({ ...p, prefix: e.target.value }))}
                    placeholder="main"
                  />
                </label>
                <label className="field">
                  <span className="field-label">{tr.remotes.accountId}</span>
                  <input
                    className="input mono"
                    value={form.accountId}
                    onChange={(e) => setForm((p) => ({ ...p, accountId: e.target.value }))}
                    placeholder="32-char Cloudflare Account ID"
                  />
                </label>
                <label className="field">
                  <span className="field-label">{tr.remotes.accessKey}</span>
                  <input
                    className="input mono"
                    value={form.accessKeyId}
                    onChange={(e) =>
                      setForm((p) => ({ ...p, accessKeyId: e.target.value }))
                    }
                    placeholder={
                      form.mode === "edit" ? tr.remotes.keepSecretPlaceholder : ""
                    }
                  />
                </label>
                <label className="field">
                  <span className="field-label">{tr.remotes.secretKey}</span>
                  <input
                    type="password"
                    className="input mono"
                    value={form.secretAccessKey}
                    onChange={(e) =>
                      setForm((p) => ({ ...p, secretAccessKey: e.target.value }))
                    }
                    placeholder={
                      form.mode === "edit"
                        ? tr.remotes.keepSecretPlaceholder
                        : "••••••••••••••••"
                    }
                  />
                </label>
              </>
            )}
          </>
        )}

        {(form.provider === "s3" || form.provider === "oss") && (
          <>
            <label className="field">
              <span className="field-label">{tr.remotes.bucket}</span>
              <input
                className="input mono"
                value={form.bucket}
                onChange={(e) => setForm((p) => ({ ...p, bucket: e.target.value }))}
                placeholder="huma-storage"
                required
              />
            </label>
            <label className="field">
              <span className="field-label">{tr.remotes.prefix}</span>
              <input
                className="input mono"
                value={form.prefix}
                onChange={(e) => setForm((p) => ({ ...p, prefix: e.target.value }))}
                placeholder="main"
              />
            </label>
            <label className="field">
              <span className="field-label">{tr.remotes.endpoint}</span>
              <input
                className="input mono"
                value={form.endpoint}
                onChange={(e) => setForm((p) => ({ ...p, endpoint: e.target.value }))}
                placeholder={
                  form.provider === "oss"
                    ? "https://oss-cn-hangzhou.aliyuncs.com"
                    : "https://s3.us-east-1.amazonaws.com"
                }
              />
            </label>
            <label className="field">
              <span className="field-label">{tr.remotes.region}</span>
              <input
                className="input mono"
                value={form.region}
                onChange={(e) => setForm((p) => ({ ...p, region: e.target.value }))}
                placeholder={form.provider === "oss" ? "oss-cn-hangzhou" : "us-east-1"}
              />
            </label>
            <label className="field">
              <span className="field-label">{tr.remotes.accessKey}</span>
              <input
                className="input mono"
                value={form.accessKeyId}
                onChange={(e) => setForm((p) => ({ ...p, accessKeyId: e.target.value }))}
                placeholder={form.mode === "edit" ? tr.remotes.keepSecretPlaceholder : ""}
              />
            </label>
            <label className="field">
              <span className="field-label">{tr.remotes.secretKey}</span>
              <input
                type="password"
                className="input mono"
                value={form.secretAccessKey}
                onChange={(e) =>
                  setForm((p) => ({ ...p, secretAccessKey: e.target.value }))
                }
                placeholder={form.mode === "edit" ? tr.remotes.keepSecretPlaceholder : "••••••••••••••••"}
              />
            </label>
            {form.provider === "s3" && (
              <label className="field span-2">
                <span className="field-label">{tr.remotes.sessionToken}</span>
                <input
                  type="password"
                  className="input mono"
                  value={form.sessionToken}
                  onChange={(e) => setForm((p) => ({ ...p, sessionToken: e.target.value }))}
                />
              </label>
            )}
          </>
        )}

        {form.provider === "webdav" && (
          <>
            <label className="field">
              <span className="field-label">{tr.remotes.webdavUrl}</span>
              <input
                className="input mono"
                value={form.webdavUrl}
                onChange={(e) => setForm((p) => ({ ...p, webdavUrl: e.target.value }))}
                placeholder="https://nas.example.com/dav/huma"
                required
              />
            </label>
            <label className="field">
              <span className="field-label">{tr.remotes.authMode}</span>
              <select
                className="select"
                value={form.webdavAuthMode}
                onChange={(e) =>
                  setForm((p) => ({
                    ...p,
                    webdavAuthMode: e.target.value as "basic" | "bearer",
                  }))
                }
              >
                <option value="basic">{tr.remotes.authBasic}</option>
                <option value="bearer">{tr.remotes.authBearer}</option>
              </select>
            </label>
            {form.webdavAuthMode === "basic" ? (
              <>
                <label className="field">
                  <span className="field-label">{tr.remotes.username}</span>
                  <input
                    className="input"
                    value={form.username}
                    onChange={(e) => setForm((p) => ({ ...p, username: e.target.value }))}
                  />
                </label>
                <label className="field">
                  <span className="field-label">{tr.remotes.password}</span>
                  <input
                    type="password"
                    className="input"
                    value={form.password}
                    onChange={(e) => setForm((p) => ({ ...p, password: e.target.value }))}
                    placeholder={form.mode === "edit" ? tr.remotes.keepSecretPlaceholder : ""}
                  />
                </label>
              </>
            ) : (
              <label className="field span-2">
                <span className="field-label">{tr.remotes.bearerToken}</span>
                <input
                  type="password"
                  className="input mono"
                  value={form.bearerToken}
                  onChange={(e) => setForm((p) => ({ ...p, bearerToken: e.target.value }))}
                  placeholder={form.mode === "edit" ? tr.remotes.keepSecretPlaceholder : ""}
                />
              </label>
            )}
          </>
        )}

        {form.provider === "local-folder" && (
          <div className="field span-2">
            <span className="field-label">{tr.remotes.localPath}</span>
            <div style={{ display: "flex", gap: 8 }}>
              <input
                className="input mono"
                style={{ flex: 1 }}
                value={form.localPath}
                onChange={(e) => setForm((p) => ({ ...p, localPath: e.target.value }))}
                placeholder="~/Library/Mobile Documents/com~apple~CloudDocs/HumaRepo"
                required
              />
              <button
                type="button"
                className="btn chrome"
                onClick={handlePickFolder}
              >
                <IconFolder size={13} />
                <span>{tr.remotes.pickFolder}</span>
              </button>
            </div>
            <span className="mg-desc" style={{ marginTop: 2 }}>
              {tr.remotes.localInitHint}
            </span>
          </div>
        )}

        {form.provider === "rclone" && (
          <>
            <label className="field">
              <span className="field-label">{tr.remotes.rcloneRemote}</span>
              <input
                className="input mono"
                value={form.rcloneRemote}
                onChange={(e) => setForm((p) => ({ ...p, rcloneRemote: e.target.value }))}
                placeholder="gdrive"
                required
              />
            </label>
            <label className="field">
              <span className="field-label">{tr.remotes.rclonePath}</span>
              <input
                className="input mono"
                value={form.rclonePath}
                onChange={(e) => setForm((p) => ({ ...p, rclonePath: e.target.value }))}
                placeholder="huma-backup"
              />
            </label>
            {tools && !tools.rclone && (
              <div className="notice-box notice-amber span-2">
                <IconAlert size={14} />
                <span>{tr.remotes.rcloneMissing}</span>
              </div>
            )}
          </>
        )}

        {/* Per-Remote Hydration Mode (ADR-6) & HUMAENC2 Encryption Tier (ADR-10) */}
        <div className="span-2 gdrive-controls-row">
          <div className="gdrive-control-group" style={{ flex: 1, justifyContent: "space-between" }}>
            <span className="field-label">
              <IconCloudDownload size={12} />
              <span>{tr.remotes.hydrationModeLabel}</span>
            </span>
            <div
              className="segmented chrome"
              role="radiogroup"
              aria-label={tr.remotes.hydrationModeLabel}
            >
              <button
                type="button"
                role="radio"
                aria-checked={form.hydrationMode === "on-demand"}
                className={`seg-btn ${form.hydrationMode === "on-demand" ? "active" : ""}`}
                onClick={() => setForm((p) => ({ ...p, hydrationMode: "on-demand" }))}
              >
                {tr.remotes.hydrationOnDemand}
              </button>
              <button
                type="button"
                role="radio"
                aria-checked={form.hydrationMode === "eager"}
                className={`seg-btn ${form.hydrationMode === "eager" ? "active" : ""}`}
                onClick={() => setForm((p) => ({ ...p, hydrationMode: "eager" }))}
              >
                {tr.remotes.hydrationEager}
              </button>
            </div>
          </div>
          <div className="mg-desc" style={{ width: "100%", marginTop: 0 }}>
            {form.hydrationMode === "on-demand"
              ? tr.remotes.hydrationOnDemandHint
              : tr.remotes.hydrationEagerHint}
          </div>
        </div>

        <label className="field span-2">
          <span className="field-label">
            <IconLock size={11} />
            <span>{tr.remotes.e2eeLabel}</span>
          </span>
          <input
            type="password"
            className="input"
            value={form.passphrase}
            disabled={form.clearEncryption && !isGdriveOauthFlow}
            onChange={(e) => setForm((p) => ({ ...p, passphrase: e.target.value }))}
            placeholder={tr.remotes.e2eePlaceholder}
          />
          {form.mode === "edit" && !isGdriveOauthFlow && (
            <label
              className="checkbox-row"
              style={{ marginTop: 4, fontSize: 12, color: "var(--muted)" }}
            >
              <input
                type="checkbox"
                checked={form.clearEncryption}
                onChange={(e) =>
                  setForm((p) => ({ ...p, clearEncryption: e.target.checked }))
                }
              />
              <span>{tr.remotes.clearEncryptionLabel}</span>
            </label>
          )}
        </label>

        {form.mode === "add" && (form.provider === "r2" || form.provider === "cf-r2") && (
          <div className="field span-2 wizard-quota-opt">
            <label className="checkbox-row">
              <input
                type="checkbox"
                checked={form.enableR2FreeQuota}
                onChange={(e) =>
                  setForm((p) => ({ ...p, enableR2FreeQuota: e.target.checked }))
                }
              />
              <span style={{ fontWeight: 540 }}>{tr.remotes.wizardR2FreeCapCheck}</span>
            </label>
            <div className="mg-desc" style={{ paddingLeft: 23, marginTop: 2 }}>
              {tr.remotes.wizardR2FreeCapHint}
            </div>
          </div>
        )}

        {form.provider === "gdrive" &&
          (form.mode === "add" || form.gdriveAuthMode === "oauth") && (
            <div className="field span-2 wizard-quota-opt">
              <label className="checkbox-row">
                <input
                  type="checkbox"
                  checked={form.enableGdriveFreeQuota}
                  onChange={(e) =>
                    setForm((p) => ({ ...p, enableGdriveFreeQuota: e.target.checked }))
                  }
                />
                <span style={{ fontWeight: 540 }}>
                  {tr.remotes.wizardGdriveFreeCapCheck}
                </span>
              </label>
              <div className="mg-desc" style={{ paddingLeft: 23, marginTop: 2 }}>
                {tr.remotes.wizardGdriveFreeCapHint}
              </div>
            </div>
          )}

        {form.provider === "gdrive" && (
          <div className="span-2 gdrive-advanced-panel">
            <button
              type="button"
              className="gdrive-advanced-toggle chrome"
              aria-expanded={advancedGdriveOpen}
              onClick={() => {
                setWizardError(null);
                setAdvancedGdriveOpen((open) => {
                  const next = !open;
                  if (
                    !next &&
                    !form.gdriveRefreshToken.trim() &&
                    !form.gdriveAccessToken.trim()
                  ) {
                    setForm((p) => ({ ...p, gdriveAuthMode: "oauth" }));
                  }
                  return next;
                });
              }}
            >
              <span className="gdrive-advanced-toggle-label">
                {advancedGdriveOpen ? (
                  <IconChevronDown size={12} />
                ) : (
                  <IconChevronRight size={12} />
                )}
                <span>{tr.remotes.gdriveAdvancedToggle}</span>
              </span>
              {form.gdriveAuthMode === "manual" ? (
                <span className="pill">{tr.remotes.gdriveModeManual}</span>
              ) : form.gdriveClientId.trim() ? (
                <span className="pill pill-green">
                  <IconCheck size={10} />
                  <span>{tr.remotes.gdriveModeOauth}</span>
                </span>
              ) : null}
            </button>

            {advancedGdriveOpen && (
              <div className="gdrive-advanced-body">
                <div className="gdrive-advanced-tabs">
                  <div
                    className="segmented chrome"
                    role="tablist"
                    aria-label={tr.remotes.authMode}
                  >
                    <button
                      type="button"
                      role="tab"
                      aria-selected={form.gdriveAuthMode === "oauth"}
                      className={`seg-btn ${form.gdriveAuthMode === "oauth" ? "active" : ""}`}
                      onClick={() => {
                        if (form.gdriveAuthMode !== "oauth") {
                          cancelActiveWizardAttempt();
                        }
                        setWizardError(null);
                        setForm((p) => ({ ...p, gdriveAuthMode: "oauth" }));
                      }}
                    >
                      {tr.remotes.gdriveModeOauth}
                    </button>
                    <button
                      type="button"
                      role="tab"
                      aria-selected={form.gdriveAuthMode === "manual"}
                      className={`seg-btn ${form.gdriveAuthMode === "manual" ? "active" : ""}`}
                      onClick={() => {
                        if (form.gdriveAuthMode !== "manual") {
                          cancelActiveWizardAttempt();
                        }
                        setWizardError(null);
                        setForm((p) => ({ ...p, gdriveAuthMode: "manual" }));
                      }}
                    >
                      {tr.remotes.gdriveModeManual}
                    </button>
                  </div>
                </div>

                {form.gdriveAuthMode === "oauth" ? (
                  <div className="form-grid">
                    {form.gdriveAppData && (
                      <label className="field span-2">
                        <span className="field-label">
                          {tr.remotes.gdriveAppDataSubpathLabel}
                        </span>
                        <input
                          className="input mono"
                          value={form.gdriveFolder}
                          onChange={(e) => {
                            setWizardError(null);
                            setForm((p) => ({ ...p, gdriveFolder: e.target.value }));
                          }}
                          placeholder={tr.remotes.gdriveAppDataSubpathPlaceholder}
                        />
                      </label>
                    )}

                    <div className="span-2 gdrive-json-panel">
                      <button
                        type="button"
                        className="gdrive-json-toggle chrome"
                        aria-expanded={gdriveJsonOpen}
                        onClick={() => setGdriveJsonOpen((v) => !v)}
                      >
                        <span style={{ display: "inline-flex", alignItems: "center", gap: 7 }}>
                          <IconGoogleDrive size={14} />
                          <span>{tr.remotes.gdrivePasteJsonToggle}</span>
                          {gdriveJsonStatus.state === "parsed" && (
                            <span className="pill pill-green">
                              <IconCheck size={10} />
                              <span>
                                {tr.remotes.gdrivePasteJsonParsed(
                                  Boolean(gdriveJsonStatus.hasSecret),
                                )}
                              </span>
                            </span>
                          )}
                        </span>
                        {gdriveJsonOpen ? (
                          <IconChevronUp size={13} />
                        ) : (
                          <IconChevronDown size={13} />
                        )}
                      </button>

                      {gdriveJsonOpen && (
                        <div className="gdrive-json-body">
                          <textarea
                            className="textarea mono"
                            rows={3}
                            value={gdriveJsonText}
                            onChange={(e) => handleGdriveJsonChange(e.target.value)}
                            placeholder={tr.remotes.gdrivePasteJsonPlaceholder}
                            spellCheck={false}
                          />
                          <div
                            style={{
                              fontSize: 12.5,
                              color:
                                gdriveJsonStatus.state === "invalid"
                                  ? "var(--mg-red)"
                                  : gdriveJsonStatus.state === "parsed"
                                    ? "var(--mg-live-text)"
                                    : "var(--mg-muted)",
                            }}
                          >
                            {gdriveJsonStatus.state === "invalid"
                              ? tr.remotes.gdrivePasteJsonInvalid
                              : gdriveJsonStatus.state === "parsed"
                                ? tr.remotes.gdrivePasteJsonParsed(
                                    Boolean(gdriveJsonStatus.hasSecret),
                                  )
                                : tr.remotes.gdrivePasteJsonHint}
                          </div>
                        </div>
                      )}
                    </div>

                    <label className="field">
                      <span className="field-label">{tr.remotes.gdriveClientId}</span>
                      <input
                        className="input mono"
                        value={form.gdriveClientId}
                        onChange={(e) => {
                          setWizardError(null);
                          setForm((p) => ({ ...p, gdriveClientId: e.target.value }));
                        }}
                        placeholder={
                          form.mode === "edit"
                            ? tr.remotes.keepSecretPlaceholder
                            : tr.remotes.gdriveClientIdPlaceholder
                        }
                      />
                    </label>
                    <label className="field">
                      <span className="field-label">{tr.remotes.gdriveClientSecret}</span>
                      <input
                        type="password"
                        className="input mono"
                        value={form.gdriveClientSecret}
                        onChange={(e) => {
                          setWizardError(null);
                          setForm((p) => ({ ...p, gdriveClientSecret: e.target.value }));
                        }}
                        placeholder={
                          form.mode === "edit"
                            ? tr.remotes.keepSecretPlaceholder
                            : tr.remotes.gdriveClientSecretPlaceholder
                        }
                      />
                    </label>
                  </div>
                ) : (
                  <div className="form-grid">
                    <label className="field">
                      <span className="field-label">{tr.remotes.gdriveClientId}</span>
                      <input
                        className="input mono"
                        value={form.gdriveClientId}
                        onChange={(e) => {
                          setWizardError(null);
                          setForm((p) => ({ ...p, gdriveClientId: e.target.value }));
                        }}
                        placeholder={
                          form.mode === "edit"
                            ? tr.remotes.keepSecretPlaceholder
                            : tr.remotes.gdriveClientIdPlaceholder
                        }
                      />
                    </label>
                    <label className="field">
                      <span className="field-label">{tr.remotes.gdriveClientSecret}</span>
                      <input
                        type="password"
                        className="input mono"
                        value={form.gdriveClientSecret}
                        onChange={(e) => {
                          setWizardError(null);
                          setForm((p) => ({ ...p, gdriveClientSecret: e.target.value }));
                        }}
                        placeholder={
                          form.mode === "edit"
                            ? tr.remotes.keepSecretPlaceholder
                            : tr.remotes.gdriveClientSecretPlaceholder
                        }
                      />
                    </label>
                    <label className="field">
                      <span className="field-label">{tr.remotes.gdriveRefreshToken}</span>
                      <input
                        type="password"
                        className="input mono"
                        value={form.gdriveRefreshToken}
                        onChange={(e) => {
                          setWizardError(null);
                          setForm((p) => ({ ...p, gdriveRefreshToken: e.target.value }));
                        }}
                        placeholder={
                          form.mode === "edit"
                            ? tr.remotes.keepSecretPlaceholder
                            : tr.remotes.gdriveRefreshTokenPlaceholder
                        }
                      />
                    </label>
                    <label className="field">
                      <span className="field-label">{tr.remotes.gdriveAccessToken}</span>
                      <input
                        type="password"
                        className="input mono"
                        value={form.gdriveAccessToken}
                        onChange={(e) => {
                          setWizardError(null);
                          setForm((p) => ({ ...p, gdriveAccessToken: e.target.value }));
                        }}
                        placeholder={
                          form.mode === "edit"
                            ? tr.remotes.keepSecretPlaceholder
                            : tr.remotes.gdriveAccessTokenPlaceholder
                        }
                      />
                    </label>
                    <div className="span-2 mg-desc" style={{ marginTop: 0 }}>
                      {isZh
                        ? "Google Drive 访问令牌仅保存在本机私密凭据存储中，不会写入共享配置或上传至第三方。"
                        : "Google Drive tokens stay privately on this device and are never written to shared config files."}
                    </div>
                  </div>
                )}
              </div>
            )}
          </div>
        )}
      </div>

      {saving && isGdriveOauthFlow && (
        <div className="notice-box notice-neutral" role="status">
          <IconSync size={14} className="spin" />
          <div style={{ display: "flex", flexDirection: "column", gap: 2 }}>
            <span style={{ fontWeight: 580, color: "var(--fg)" }}>
              {tr.remotes.gdriveOauthWaiting}
            </span>
            <span className="mg-desc" style={{ marginTop: 0 }}>
              {isZh
                ? "已在浏览器打开 Google 授权页。完成登录后 Huma 会自动接收回调并将令牌安全保存在本机。"
                : "Your browser has opened the Google sign-in page. Once approved, Huma will save the token locally."}
            </span>
          </div>
        </div>
      )}

      {wizardError && (
        <div className="notice-box notice-red" role="alert">
          <IconAlert size={14} />
          <span className="selectable" style={{ overflowWrap: "anywhere" }}>
            {wizardError}
          </span>
        </div>
      )}

      <div
        style={{
          display: "flex",
          flexWrap: "wrap",
          alignItems: "center",
          justifyContent: "space-between",
          gap: 10,
          paddingTop: 10,
          borderTop: "1px solid var(--line-2)",
        }}
      >
        <label className="checkbox-row">
          <input
            type="checkbox"
            checked={form.setAsDefault}
            onChange={(e) => setForm((p) => ({ ...p, setAsDefault: e.target.checked }))}
          />
          <span>{tr.remotes.setAsDefaultCheck}</span>
        </label>

        <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
          <button
            type="button"
            className="btn chrome"
            onClick={closeWizard}
          >
            {tr.remotes.wizardCancel}
          </button>
          <button
            type="submit"
            className="btn btn-primary chrome"
            disabled={saving}
          >
            {saving && isGdriveOauthFlow ? (
              <>
                <IconSync size={13} className="spin" />
                <span>{tr.remotes.gdriveOauthWaiting}</span>
              </>
            ) : saving ? (
              tr.remotes.wizardUpdating
            ) : isGdriveOauthFlow ? (
              <>
                <IconGoogleDrive size={14} />
                <span>
                  {form.mode === "edit"
                    ? tr.remotes.gdriveReauthSave
                    : tr.remotes.gdriveOauthAction}
                </span>
              </>
            ) : form.provider === "cf-r2" && form.mode === "add" ? (
              <>
                <IconCloudflare size={15} />
                <span>{tr.remotes.oauthAction}</span>
              </>
            ) : form.mode === "edit" ? (
              tr.remotes.wizardSaveEdit
            ) : (
              tr.remotes.wizardSave
            )}
          </button>
        </div>
      </div>
    </>
  );

  const addRemoteButton = (
    <button
      type="button"
      className="btn btn-primary mg-btn-cta chrome"
      data-kubai-trigger=""
      onClick={() => (wizardOpen ? closeWizard() : openAddWizard())}
    >
      <IconPlus size={13} />
      <span>{tr.remotes.addBtn}</span>
    </button>
  );

  return (
    <div className={`${embedded ? "" : "page-scroll "}mg-view mg-view-remotes${embedded ? " is-embedded" : ""}`}>
      <div className="page-wrap">
        {!embedded && (
          <div className="page-header">
            <div>
              <h1 className="page-title">{tr.remotes.title}</h1>
              <p className="page-subtitle">
                {isZh
                  ? "直接同步到你自己的云存储或本地目录，凭据与加密口令仅保存在本机"
                  : "Sync directly to your own cloud storage or local folder — credentials and passphrases stay on this device"}
              </p>
            </div>
            {addRemoteButton}
          </div>
        )}

        {/* Guided Mount Destination Wizard (Add Mode Only) */}
        {wizardOpen && (
          <form className="mg-wizard-card" onSubmit={handleSave}>
            <div style={{ display: "flex", flexDirection: "column", gap: 16 }}>
              <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: 10 }}>
                <h2 style={{ margin: 0, fontSize: 15, fontWeight: 600, color: "var(--mg-fg)" }}>
                  {tr.remotes.wizardTitleAdd}
                </h2>
                <button
                  type="button"
                  className="btn btn-sm btn-ghost chrome"
                  onClick={closeWizard}
                >
                  {tr.remotes.wizardCancel}
                </button>
              </div>

              <div className="mg-sync-tip-strip">
                <IconLock size={13} />
                <span>
                  {isZh
                    ? "多设备互通：在每台电脑挂载同一个云端目录，并填写相同的端到端加密口令即可自动双向同步。"
                    : "Multi-device sync: mount the same cloud path with the same encryption passphrase on each computer."}
                </span>
              </div>

              {/* Visual Provider Card Grid (7 Personal Cloud & Local Destinations) */}
              <div style={{ display: "flex", flexDirection: "column", gap: 7 }}>
                <span className="field-label">{tr.remotes.providerLabel}</span>
                <div className="provider-card-grid" role="radiogroup" aria-label={tr.remotes.providerLabel}>
                  {WIZARD_PROVIDER_CARDS.map((cardId) => {
                    const active =
                      cardId === "cloudflare-r2"
                        ? form.provider === "cf-r2" || form.provider === "r2"
                        : form.provider === cardId;
                    const badge =
                      cardId === "cloudflare-r2"
                        ? { label: isZh ? "推荐 · 10GB 免费" : "10 GB Free", tone: "pill-live" }
                        : cardId === "gdrive"
                          ? { label: isZh ? "一键登录" : "1-Click OAuth", tone: "pill-blue" }
                          : cardId === "local-folder"
                            ? { label: "iCloud / NAS", tone: "" }
                            : null;
                    const cardLabel =
                      cardId === "cloudflare-r2"
                        ? tr.remotes.providerCardR2
                        : cardId === "oss"
                          ? tr.remotes.providerCardOss
                          : tr.remotes.providers[cardId];
                    return (
                      <button
                        key={cardId}
                        type="button"
                        role="radio"
                        aria-checked={active}
                        className={`provider-card chrome ${active ? "active" : ""}`}
                        onClick={() => {
                          if (!active) {
                            cancelActiveWizardAttempt();
                          }
                          setWizardError(null);
                          if (cardId === "gdrive") {
                            setAdvancedGdriveOpen(false);
                            resetGdriveJsonHelper(false);
                          }
                          setForm((prev) => {
                            const targetProvider: RemoteProvider =
                              cardId === "cloudflare-r2"
                                ? prev.provider === "r2" || prev.provider === "cf-r2"
                                  ? prev.provider
                                  : "r2"
                                : cardId;
                            const isAutoName =
                              prev.mode === "add" &&
                              (!prev.name.trim() ||
                                prev.name === defaultRemoteNameForProvider(remotes, prev.provider));
                            return {
                              ...prev,
                              provider: targetProvider,
                              name: isAutoName
                                ? defaultRemoteNameForProvider(remotes, targetProvider)
                                : prev.name,
                              gdriveAuthMode:
                                targetProvider === "gdrive" ? "oauth" : prev.gdriveAuthMode,
                              region:
                                targetProvider === "r2" || targetProvider === "cf-r2"
                                  ? "auto"
                                  : targetProvider === "oss"
                                    ? "oss-cn-hangzhou"
                                    : prev.region || "us-east-1",
                            };
                          });
                        }}
                      >
                        <div className="provider-card-top">
                          <span className="provider-card-icon">{renderProviderIcon(cardId)}</span>
                          {badge && <span className={`pill ${badge.tone}`}>{badge.label}</span>}
                        </div>
                        <span className="provider-card-name truncate">{cardLabel}</span>
                      </button>
                    );
                  })}
                </div>
              </div>

              {renderRemoteFormBody(false)}
            </div>
          </form>
        )}

        {/* Configured Remotes — Independent Borderless #181818 Cards (Zero Outer Wireframe Cage) */}
        {remotes.length === 0 ? (
          <div className="list">
            <div className="empty-state">
              <div className="empty-state-title">{tr.remotes.emptyTitle}</div>
              <div className="empty-state-desc">{tr.remotes.emptyDesc}</div>
              <button
                type="button"
                className="btn btn-primary btn-sm mg-btn-cta-sm chrome"
                data-kubai-trigger=""
                style={{ marginTop: 10 }}
                onClick={openAddWizard}
              >
                <IconPlus size={13} />
                <span>{tr.remotes.addBtn}</span>
              </button>
            </div>
          </div>
        ) : (
          <div className="mg-remotes-list">
            {remotes.map((r) => {
              const quotaSupported = isQuotaSupportedRemote(r);
              const modeAMaintenance = supportsModeAMaintenance(r);
              const gdriveRemote = isGdriveRemote(r);
              const report = quotas[r.name] ?? null;
              const isLoadingQuota = Boolean(loadingQuotas[r.name]);
              const quotaErr = quotaErrors[r.name] ?? null;
              const isExpanded = expandedQuotaRemote === r.name;
              const isEditing = editingRemoteName === r.name;
              const meter = report && report.supported ? getQuotaMeterSummary(report) : null;
              const draft =
                drafts[r.name] ??
                quotaPolicyToDraft(report?.policy ?? r.quota, defaultFreePresetForRemote(r, report));
              const isSavingPolicy = savingQuotaRemote === r.name;
              const isOptimizing = optimizeBusyRemote === r.name;
              const optimizeResultMessage = optimizeResults[r.name] ?? null;

              const gdriveCapacity = gdriveRemote ? resolveGoogleDriveCapacity(report) : null;
              const freeTierContextLabel = report
                ? gdriveRemote
                  ? gdriveCapacity?.unlimited
                    ? tr.quota.gdriveUnlimitedContext
                    : gdriveCapacity?.isFreeTier && report.freeTier
                      ? tr.quota.gdriveFreeContext(report.freeTier.usagePercent)
                      : gdriveCapacity?.formattedTotal &&
                          meter?.displayPercent !== null &&
                          meter?.displayPercent !== undefined
                        ? tr.quota.gdriveStorageContext(
                            meter.displayPercent,
                            gdriveCapacity.formattedTotal,
                          )
                        : null
                  : report.freeTier
                    ? tr.quota.r2FreeContext(report.freeTier.usagePercent)
                    : null
                : null;

              const presetOptions: Array<[RemoteQuotaPreset, string]> = gdriveRemote
                ? [
                    ["gdrive-free", tr.quota.presetGdriveFree],
                    ["custom", tr.quota.presetCustom],
                    ["unlimited", tr.quota.presetUnlimited],
                  ]
                : [
                    ["r2-free", tr.quota.presetR2Free],
                    ["custom", tr.quota.presetCustom],
                    ["unlimited", tr.quota.presetUnlimited],
                  ];

              const hasE2ee =
                r.encTier === "e2ee-x25519" ||
                r.hasEncryptionPassphrase ||
                r.encTier === "e2ee-passphrase";
              const hydrationMode = r.hydrationMode ?? "on-demand";
              const breakdownItems = report
                ? buildHumanQuotaBreakdownItems(report, freeTierContextLabel, tr)
                : [];

              const pullProgress: PullProgressReport | null =
                daemon?.state?.pullProgress?.remoteName === r.name
                  ? daemon.state.pullProgress
                  : null;

              const isPullingThis =
                pullingRemoteName === r.name ||
                localPullingRemote === r.name ||
                (daemon?.state?.phase === "pulling" && daemon?.state?.activeRemote === r.name) ||
                Boolean(pullProgress);

              const pullPct = computePullProgressPercent(pullProgress);
              const pullStageLabel = pullProgress
                ? formatPullStageLabel(pullProgress.stage, tr)
                : null;
              const pullSummaryTip = pullProgress
                ? formatOverviewPullStripText(pullProgress, tr)
                : null;

              const isSyncingThis =
                syncingRemoteName === r.name ||
                (daemon?.state?.phase === "uploading" && daemon?.state?.activeRemote === r.name) ||
                (daemon?.state?.phase === "uploading" &&
                  daemon?.state?.uploadProgress?.remoteName === r.name);

              const uploadProgress: UploadProgressReport | null =
                daemon?.state?.uploadProgress?.remoteName === r.name
                  ? daemon.state.uploadProgress
                  : null;

              const uploadPct = (() => {
                if (!uploadProgress) return null;
                if (uploadProgress.totalBytes > 0 && uploadProgress.completedBytes > 0) {
                  return Math.min(
                    100,
                    Math.max(
                      2,
                      Math.round((uploadProgress.completedBytes / uploadProgress.totalBytes) * 100),
                    ),
                  );
                }
                if (uploadProgress.totalObjects > 0) {
                  return Math.min(
                    100,
                    Math.max(
                      2,
                      Math.round(
                        (uploadProgress.completedObjects / uploadProgress.totalObjects) * 100,
                      ),
                    ),
                  );
                }
                return null;
              })();

              const uploadStageLabel = uploadProgress
                ? uploadProgress.stage === "preparing"
                  ? tr.remotes.uploadStagePreparing
                  : uploadProgress.stage === "committing"
                    ? tr.remotes.uploadStageCommitting
                    : tr.remotes.uploadStageUploading
                : null;

              const cleanDaemonError = daemon?.state?.lastError
                ? stripAnsi(daemon.state.lastError).trim()
                : "";
              const daemonErrTarget =
                daemon?.state?.activeRemote ??
                daemon?.state?.lastSync?.remoteName ??
                daemon?.state?.remoteName ??
                null;
              const errorMatchesRemote =
                Boolean(cleanDaemonError) &&
                (daemonErrTarget === r.name || (!daemonErrTarget && r.isDefault));
              const errorDismissKey = `${r.name}::${cleanDaemonError}`;
              const showRemoteError = errorMatchesRemote && !dismissedErrors[errorDismissKey];

              const isMenuOpen = openMenuRemote === r.name;
              const isRemoteBusy = busyRemote === r.name;
              const pullMenuLabel = isPullingThis
                ? tr.remotes.pulling
                : isZh
                  ? "拉取云端"
                  : "Pull from Cloud";

              const lastSyncTimestamp = r.isDefault
                ? daemon?.state?.lastUploadAt || daemon?.state?.lastPullAt || r.updatedAt
                : r.updatedAt;
              const metaSegments: string[] = [
                isZh
                  ? `上次同步 ${formatRelativeTime(lastSyncTimestamp, locale)}`
                  : `Last synced ${formatRelativeTime(lastSyncTimestamp, locale)}`,
              ];
              if (r.encTier === "e2ee-x25519") {
                metaSegments.push(isZh ? "端到端加密已开启 (X25519)" : "E2EE enabled (X25519)");
              } else if (hasE2ee) {
                metaSegments.push(isZh ? "端到端加密已开启" : "E2EE enabled");
              } else if (r.providerHint === "git-remote") {
                metaSegments.push(tr.remotes.plainGitBadge);
              }
              metaSegments.push(
                hydrationMode === "eager"
                  ? tr.remotes.hydrationBadgeEager
                  : tr.remotes.hydrationBadgeLazy,
              );

              const pctText =
                meter && meter.displayPercent !== null
                  ? meter.displayPercent >= 1 || meter.displayPercent === 0
                    ? `${Math.round(meter.displayPercent)}%`
                    : `${meter.displayPercent.toFixed(1)}%`
                  : null;
              const packfileBreakdown = breakdownItems.find((item) => item.key === "packfiles");
              const rightQuotaParts: string[] = [];
              if (packfileBreakdown && packfileBreakdown.label) {
                rightQuotaParts.push(`${packfileBreakdown.label} ${packfileBreakdown.value}`);
              } else if (breakdownItems[0]?.label && breakdownItems[0]?.value) {
                rightQuotaParts.push(`${breakdownItems[0].label} ${breakdownItems[0].value}`);
              }
              if (pctText) {
                rightQuotaParts.push(pctText);
              } else if (meter && !meter.hasCap) {
                rightQuotaParts.push(tr.quota.unlimitedLabel);
              }
              const quotaRightSummary = rightQuotaParts.join(" · ");

              return (
                <div
                  key={r.name}
                  className={`remote-entry${isMenuOpen ? " is-menu-open" : ""}`}
                >
                  <div className="remote-entry-head">
                    <div className="mg-remote-lead">
                      <div className="mg-remote-icon-box" aria-hidden="true">
                        {renderProviderIcon(gdriveRemote ? "gdrive" : r.providerHint, 22)}
                      </div>
                      <div className="mg-remote-info">
                        <div className="mg-remote-title-row">
                          <span className="mg-remote-name">{r.name}</span>
                          <span className="mg-remote-provider">
                            {tr.remotes.providers[r.providerHint] ?? r.kind}
                          </span>
                          {r.isDefault && (
                            <span className="pill pill-live">
                              {isZh ? "默认" : "Default"}
                            </span>
                          )}
                        </div>

                        <div
                          className="mono selectable truncate mg-remote-url"
                          title={r.endpoint ? `${r.url} · ${r.endpoint}` : r.url}
                        >
                          {r.url}
                          {r.endpoint ? ` · ${r.endpoint}` : ""}
                        </div>

                        <div className="tabular mg-remote-meta">
                          {metaSegments.join(" · ")}
                        </div>
                      </div>
                    </div>

                    {/* Strictly 3 Clean Controls: Monochrome Sync + Quiet Edit + ••• Overflow Menu */}
                    <div className="mg-remote-actions">
                      <button
                        type="button"
                        className="btn btn-primary btn-sm mg-btn-cta-sm chrome"
                        data-kubai-trigger=""
                        onClick={() => void onSyncRemote(r.name)}
                        disabled={isRemoteBusy || isSyncingThis || isPullingThis}
                      >
                        {isSyncingThis && <IconSync size={12} className="spin" />}
                        <span>{isSyncingThis ? tr.remotes.syncing : tr.remotes.syncThis}</span>
                      </button>

                      {r.providerHint !== "git-remote" && (
                        <button
                          type="button"
                          className={`btn btn-sm mg-btn-card-quiet chrome ${isEditing ? "btn-active-soft" : ""}`}
                          onClick={() => openEditWizard(r)}
                          disabled={isRemoteBusy}
                          aria-expanded={isEditing}
                        >
                          {tr.remotes.edit}
                        </button>
                      )}

                      <div
                        className="sp-overflow-wrap"
                        ref={isMenuOpen ? openMenuWrapRef : undefined}
                      >
                        <button
                          type="button"
                          className="sp-overflow-trigger mg-overflow-pill chrome"
                          data-kubai-trigger=""
                          aria-haspopup="menu"
                          aria-expanded={isMenuOpen}
                          aria-label={isZh ? `${r.name} 更多操作` : `More actions for ${r.name}`}
                          disabled={isRemoteBusy}
                          onClick={() =>
                            setOpenMenuRemote((prev) => (prev === r.name ? null : r.name))
                          }
                        >
                          <IconMoreHorizontal size={16} />
                        </button>

                        {isMenuOpen && (
                          <div
                            className="sp-overflow-menu"
                            role="menu"
                            aria-label={isZh ? `${r.name} 操作菜单` : `${r.name} actions`}
                            onKeyDown={handleOverflowMenuKeyDown}
                          >
                            <button
                              type="button"
                              role="menuitem"
                              className="sp-overflow-item chrome"
                              title={tr.remotes.pullThis}
                              disabled={isRemoteBusy || isPullingThis || isSyncingThis}
                              onClick={() => {
                                setOpenMenuRemote(null);
                                void handlePullThis(r.name);
                              }}
                            >
                              <span className="sp-overflow-item-main">
                                {isPullingThis ? (
                                  <IconSync size={13} className="spin" />
                                ) : (
                                  <IconCloudDownload size={13} />
                                )}
                                <span>{pullMenuLabel}</span>
                              </span>
                            </button>

                            <button
                              type="button"
                              role="menuitem"
                              className="sp-overflow-item chrome"
                              disabled={testingName === r.name || isRemoteBusy}
                              onClick={() => {
                                setOpenMenuRemote(null);
                                void handleTest(r.name);
                              }}
                            >
                              <span className="sp-overflow-item-main">
                                <IconSync
                                  size={13}
                                  className={testingName === r.name ? "spin" : undefined}
                                />
                                <span>
                                  {testingName === r.name ? tr.remotes.testing : tr.remotes.testConn}
                                </span>
                              </span>
                            </button>

                            {quotaSupported && (
                              <button
                                type="button"
                                role="menuitem"
                                className="sp-overflow-item chrome"
                                onClick={() => {
                                  setOpenMenuRemote(null);
                                  toggleQuotaDrawer(r);
                                }}
                              >
                                <span className="sp-overflow-item-main">
                                  <IconSliders size={13} />
                                  <span>{tr.maintenance.toggleBtn}</span>
                                </span>
                                {isExpanded && <IconCheck size={12} />}
                              </button>
                            )}

                            {!r.isDefault && (
                              <button
                                type="button"
                                role="menuitem"
                                className="sp-overflow-item chrome"
                                disabled={isRemoteBusy}
                                onClick={() => {
                                  setOpenMenuRemote(null);
                                  void handleSetDefault(r.name);
                                }}
                              >
                                <span className="sp-overflow-item-main">
                                  <IconCheck size={13} />
                                  <span>{tr.remotes.setDefault}</span>
                                </span>
                              </button>
                            )}

                            <div className="sp-overflow-divider" role="separator" />

                            {(r.hasStoredCredentials || r.hasEncryptionPassphrase) && (
                              <button
                                type="button"
                                role="menuitem"
                                className="sp-overflow-item is-danger chrome"
                                disabled={isRemoteBusy}
                                onClick={() => {
                                  setOpenMenuRemote(null);
                                  setConfirmAction({ kind: "clear-creds", remote: r });
                                }}
                              >
                                <span className="sp-overflow-item-main">
                                  <IconLock size={13} />
                                  <span>{`${tr.remotes.clearCreds}…`}</span>
                                </span>
                              </button>
                            )}

                            <button
                              type="button"
                              role="menuitem"
                              className="sp-overflow-item is-danger chrome"
                              disabled={isRemoteBusy}
                              onClick={() => {
                                setOpenMenuRemote(null);
                                setConfirmAction({ kind: "remove", remote: r });
                              }}
                            >
                              <span className="sp-overflow-item-main">
                                <IconX size={13} />
                                <span>{isZh ? "移除上游…" : "Remove Remote…"}</span>
                              </span>
                            </button>
                          </div>
                        )}
                      </div>
                    </div>
                  </div>

                  {/* Live Pull Progress Strip (per-remote wave, object, byte & session progress) */}
                  {pullProgress && pullStageLabel && (
                    <div
                      className="remote-upload-strip remote-pull-strip"
                      role="status"
                      aria-live="polite"
                      title={pullSummaryTip ?? undefined}
                    >
                      <div className="remote-upload-head">
                        <div className="remote-upload-main">
                          <IconCloudDownload size={12} />
                          <span className="remote-upload-stage">{pullStageLabel}</span>
                          <div className="remote-upload-metrics tabular">
                            {pullProgress.totalWaves > 0 && (
                              <>
                                <span className="quota-sep" aria-hidden="true">
                                  ·
                                </span>
                                <span>
                                  {tr.remotes.uploadWaveLabel(
                                    Math.min(
                                      pullProgress.totalWaves,
                                      Math.max(1, pullProgress.completedWaves || 1),
                                    ),
                                    pullProgress.totalWaves,
                                  )}
                                </span>
                              </>
                            )}
                            {pullProgress.totalObjects > 0 && (
                              <>
                                <span className="quota-sep" aria-hidden="true">
                                  ·
                                </span>
                                <span className="mono">
                                  {tr.remotes.uploadObjectsCount(
                                    pullProgress.completedObjects,
                                    pullProgress.totalObjects,
                                  )}
                                </span>
                              </>
                            )}
                            {pullProgress.downloadedBytes > 0 && (
                              <>
                                <span className="quota-sep" aria-hidden="true">
                                  ·
                                </span>
                                <span className="mono">
                                  {pullProgress.totalBytes > 0 &&
                                  pullProgress.totalBytes >= pullProgress.downloadedBytes
                                    ? `${formatQuotaBytes(pullProgress.downloadedBytes)} / ${formatQuotaBytes(pullProgress.totalBytes)}`
                                    : formatQuotaBytes(pullProgress.downloadedBytes)}
                                </span>
                              </>
                            )}
                            {pullProgress.pulledSessions > 0 && (
                              <>
                                <span className="quota-sep" aria-hidden="true">
                                  ·
                                </span>
                                <span>
                                  {tr.overview.pullAppliedSessions(pullProgress.pulledSessions)}
                                </span>
                              </>
                            )}
                          </div>
                        </div>
                        {pullPct !== null && (
                          <span className="remote-upload-pct mono tabular">{pullPct}%</span>
                        )}
                      </div>

                      <div className="upload-progress-track" aria-hidden="true">
                        <div
                          className={`upload-progress-fill pull-fill ${
                            pullPct === null ? "indeterminate" : ""
                          }`}
                          style={pullPct !== null ? { width: `${pullPct}%` } : undefined}
                        />
                      </div>
                    </div>
                  )}

                  {/* Live Upload Progress Strip (per-remote wave & byte progress) */}
                  {uploadProgress && uploadStageLabel && (
                    <div className="remote-upload-strip" role="status" aria-live="polite">
                      <div className="remote-upload-head">
                        <div className="remote-upload-main">
                          <IconSync size={12} className="spin" />
                          <span className="remote-upload-stage">{uploadStageLabel}</span>
                          <div className="remote-upload-metrics tabular">
                            {uploadProgress.totalObjects > 0 && (
                              <>
                                <span className="quota-sep" aria-hidden="true">
                                  ·
                                </span>
                                <span className="mono">
                                  {tr.remotes.uploadObjectsCount(
                                    uploadProgress.completedObjects,
                                    uploadProgress.totalObjects,
                                  )}
                                </span>
                              </>
                            )}
                            {uploadProgress.totalBytes > 0 && (
                              <>
                                <span className="quota-sep" aria-hidden="true">
                                  ·
                                </span>
                                <span className="mono">
                                  {formatQuotaBytes(uploadProgress.completedBytes)} /{" "}
                                  {formatQuotaBytes(uploadProgress.totalBytes)}
                                </span>
                              </>
                            )}
                            {uploadProgress.totalWaves > 0 && (
                              <>
                                <span className="quota-sep" aria-hidden="true">
                                  ·
                                </span>
                                <span>
                                  {tr.remotes.uploadWaveLabel(
                                    uploadProgress.waveIndex,
                                    uploadProgress.totalWaves,
                                  )}
                                </span>
                              </>
                            )}
                          </div>
                        </div>
                        {uploadPct !== null && (
                          <span className="remote-upload-pct mono tabular">{uploadPct}%</span>
                        )}
                      </div>

                      {uploadProgress.detail && (
                        <div className="remote-upload-detail truncate" title={uploadProgress.detail}>
                          {uploadProgress.detail}
                        </div>
                      )}

                      <div className="upload-progress-track" aria-hidden="true">
                        <div
                          className={`upload-progress-fill ${
                            uploadPct === null ? "indeterminate" : ""
                          }`}
                          style={uploadPct !== null ? { width: `${uploadPct}%` } : undefined}
                        />
                      </div>
                    </div>
                  )}

                  {/* Readable Dismissible Upload Error Strip (never hides root cause) */}
                  {showRemoteError && (
                    <div className="remote-error-strip" role="alert">
                      <div className="remote-error-copy">
                        <span className="remote-error-icon" aria-hidden="true">
                          <IconAlert size={13} />
                        </span>
                        <div className="remote-error-text selectable">
                          <span className="remote-error-label">{tr.remotes.syncErrorLabel}:</span>
                          <span>{cleanDaemonError}</span>
                        </div>
                      </div>
                      <button
                        type="button"
                        className="icon-btn plain chrome"
                        aria-label={tr.remotes.dismissError}
                        title={tr.remotes.dismissError}
                        onClick={() =>
                          setDismissedErrors((prev) => ({ ...prev, [errorDismissKey]: true }))
                        }
                      >
                        <IconX size={11} />
                      </button>
                    </div>
                  )}

                  {/* Live Storage Usage & Crisp 4px Monochrome Capacity Bar (comp-04) */}
                  {quotaSupported && (
                    <div className="quota-strip">
                      <div className="quota-strip-head tabular">
                        <div className="mg-quota-left">
                          {meter && report ? (
                            <>
                              <span
                                className={`quota-usage-val ${
                                  meter.tone === "danger"
                                    ? "tone-danger"
                                    : meter.tone === "warn"
                                      ? "tone-warn"
                                      : ""
                                }`}
                              >
                                {isZh ? `已用 ${meter.compactLabel}` : `Used ${meter.compactLabel}`}
                              </span>
                              {report.overCap ? (
                                <span className="pill pill-red">{tr.quota.overCapBadge}</span>
                              ) : report.overWarning ? (
                                <span className="pill pill-amber">{tr.quota.warnBadge}</span>
                              ) : null}
                            </>
                          ) : isLoadingQuota ? (
                            <span style={{ color: "var(--mg-muted)" }}>{tr.quota.loading}</span>
                          ) : quotaErr ? (
                            <span style={{ color: "var(--mg-muted)" }}>{tr.quota.loadError}</span>
                          ) : (
                            <span style={{ color: "var(--mg-muted)" }}>{tr.quota.usageLabel}</span>
                          )}
                        </div>

                        <div className="mg-quota-right">
                          {quotaRightSummary && (
                            <span title={freeTierContextLabel ?? undefined}>
                              {quotaRightSummary}
                            </span>
                          )}
                          <button
                            type="button"
                            className="icon-btn plain mg-quota-refresh-btn chrome"
                            data-kubai-trigger=""
                            title={tr.quota.refresh}
                            aria-label={tr.quota.refresh}
                            disabled={isLoadingQuota}
                            onClick={() => void loadQuota(r.name, { forceRefresh: true })}
                          >
                            <IconSync size={12} className={isLoadingQuota ? "spin" : undefined} />
                          </button>
                        </div>
                      </div>

                      {quotaErr && !isLoadingQuota && (
                        <div className="mg-quota-err-note" role="status">
                          <span className="mg-quota-err-text selectable">
                            <IconAlert size={13} className="mg-quota-err-icon" />
                            <span>{quotaErr}</span>
                          </span>
                          <button
                            type="button"
                            className="btn-link chrome"
                            onClick={() => void loadQuota(r.name, { forceRefresh: true })}
                          >
                            {isZh ? "重新获取" : "Retry"}
                          </button>
                        </div>
                      )}

                      {meter && report && meter.capBytes !== null && (
                        <div className="quota-track" aria-hidden="true">
                          <div
                            className={`quota-fill ${
                              meter.tone === "danger"
                                ? "danger"
                                : meter.tone === "warn"
                                  ? "warn"
                                  : ""
                            }`}
                            style={{ width: `${meter.barPercent}%` }}
                          />
                        </div>
                      )}
                    </div>
                  )}

                  {/* Inline Edit Remote Configuration Drawer (never shows Add provider grid) */}
                  {isEditing && (
                    <form className="remote-edit-drawer" onSubmit={handleSave}>
                      <div className="remote-edit-drawer-head">
                        <div style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: 8, minWidth: 0 }}>
                          <span className="tag-chip">
                            {renderProviderIcon(gdriveRemote ? "gdrive" : r.providerHint, 13)}
                            <span>{tr.remotes.providers[r.providerHint] ?? r.kind}</span>
                          </span>
                          <span style={{ fontSize: 13, fontWeight: 600 }}>
                            {tr.remotes.inlineEditHeading}
                          </span>
                          <span className="mono" style={{ fontSize: 12, color: "var(--muted)" }}>
                            {r.name}
                          </span>
                        </div>
                        <button
                          type="button"
                          className="btn btn-sm btn-ghost chrome"
                          onClick={closeWizard}
                        >
                          {tr.remotes.wizardCancel}
                        </button>
                      </div>
                      {renderRemoteFormBody(true)}
                    </form>
                  )}

                  {/* Expandable Storage Quota & One-Click Cloud Storage Optimization Drawer */}
                  {quotaSupported && isExpanded && (
                    <div className="quota-drawer">
                          {/* Quota Cap Policy Section */}
                          <div className="quota-drawer-section">
                            <div className="quota-drawer-row">
                              <span className="field-label">{tr.quota.presetLabel}</span>
                              <div className="segmented chrome">
                                {presetOptions.map(([presetId, presetLabel]) => (
                                  <button
                                    key={presetId}
                                    type="button"
                                    className={`seg-btn ${draft.preset === presetId ? "active" : ""}`}
                                    onClick={() =>
                                      updateDraft(r, {
                                        preset: presetId,
                                        ...(presetId === "r2-free" ? { customGb: "9.5" } : {}),
                                        ...(presetId === "gdrive-free" ? { customGb: "14" } : {}),
                                      })
                                    }
                                  >
                                    {presetLabel}
                                  </button>
                                ))}
                              </div>
                            </div>

                            {draft.preset !== "unlimited" && (
                              <div className="quota-inline-inputs">
                                {draft.preset === "custom" && (
                                  <label className="field" style={{ maxWidth: 160 }}>
                                    <span className="field-label">{tr.quota.customGbLabel}</span>
                                    <input
                                      type="number"
                                      className="input input-sm mono tabular"
                                      min={0.1}
                                      step={0.5}
                                      value={draft.customGb}
                                      onChange={(e) =>
                                        updateDraft(r, { customGb: e.target.value })
                                      }
                                    />
                                  </label>
                                )}
                                <label className="field" style={{ maxWidth: 160 }}>
                                  <span className="field-label">{tr.quota.warnPercentLabel}</span>
                                  <input
                                    type="number"
                                    className="input input-sm mono tabular"
                                    min={10}
                                    max={99}
                                    value={draft.warnPercent}
                                    onChange={(e) =>
                                      updateDraft(r, {
                                        warnPercent: Number(e.target.value) || 80,
                                      })
                                    }
                                  />
                                </label>
                                <button
                                  type="button"
                                  className="btn btn-sm btn-primary chrome"
                                  disabled={isSavingPolicy || isOptimizing}
                                  onClick={() => void handleSaveQuotaPolicy(r)}
                                >
                                  {isSavingPolicy
                                    ? tr.quota.savingPolicy
                                    : tr.quota.savePolicyBtn}
                                </button>
                              </div>
                            )}
                            {draft.preset === "unlimited" && (
                              <div>
                                <button
                                  type="button"
                                  className="btn btn-sm btn-primary chrome"
                                  disabled={isSavingPolicy || isOptimizing}
                                  onClick={() => void handleSaveQuotaPolicy(r)}
                                >
                                  {isSavingPolicy
                                    ? tr.quota.savingPolicy
                                    : tr.quota.savePolicyBtn}
                                </button>
                              </div>
                            )}
                          </div>

                          {/* Simple Plain-Language One-Click Cloud Storage Optimization */}
                          {modeAMaintenance && (
                            <div className="maint-panel">
                              <div className="maint-header">
                                <span className="field-label">{tr.maintenance.optimizeHeading}</span>
                              </div>
                              <div className="maint-action-block">
                                <div className="maint-action-copy">
                                  <div className="mg-desc" style={{ marginTop: 0 }}>
                                    {tr.maintenance.optimizeDesc}
                                  </div>
                                </div>

                                <div className="maint-btn-row">
                                  <button
                                    type="button"
                                    className="btn btn-sm chrome"
                                    disabled={isOptimizing || isSavingPolicy}
                                    onClick={() => void handleOptimizeRemote(r)}
                                  >
                                    {isOptimizing && <IconSync size={12} className="spin" />}
                                    <span>
                                      {isOptimizing
                                        ? tr.maintenance.optimizingBtn
                                        : tr.maintenance.optimizeBtn}
                                    </span>
                                  </button>
                                </div>

                                {optimizeResultMessage && (
                                  <div className="notice-box notice-green" style={{ fontSize: 12 }}>
                                    <IconCheck size={13} />
                                    <span className="tabular">{optimizeResultMessage}</span>
                                  </div>
                                )}
                              </div>
                            </div>
                          )}
                    </div>
                  )}
                </div>
              );
            })}
          </div>
        )}
      </div>

      {/* P0 Safety Confirmation Modal for Destructive Remote Actions */}
      {confirmAction && (
        <div
          className="sp-confirm-backdrop"
          role="presentation"
          onClick={(e) => {
            if (e.target === e.currentTarget && busyRemote !== confirmAction.remote.name) {
              setConfirmAction(null);
            }
          }}
        >
          <div
            className="sp-confirm-modal"
            role="dialog"
            aria-modal="true"
            aria-labelledby="remote-confirm-title"
            aria-describedby="remote-confirm-desc"
          >
            <div className="sp-confirm-head">
              <h2 id="remote-confirm-title" className="sp-confirm-title">
                {confirmAction.kind === "clear-creds"
                  ? isZh
                    ? `清除「${confirmAction.remote.name}」的本地凭据？`
                    : `Clear credentials for "${confirmAction.remote.name}"?`
                  : isZh
                    ? `移除上游「${confirmAction.remote.name}」？`
                    : `Remove remote "${confirmAction.remote.name}"?`}
              </h2>
              <button
                type="button"
                className="icon-btn plain chrome"
                aria-label={tr.remotes.wizardCancel}
                disabled={busyRemote === confirmAction.remote.name}
                onClick={() => setConfirmAction(null)}
              >
                <IconX size={12} />
              </button>
            </div>

            <div className="sp-confirm-target">
              {renderProviderIcon(
                isGdriveRemote(confirmAction.remote)
                  ? "gdrive"
                  : confirmAction.remote.providerHint,
                18,
              )}
              <div className="sp-confirm-target-copy">
                <span className="sp-confirm-target-name truncate">
                  {confirmAction.remote.name}
                </span>
                <span className="sp-confirm-target-url mono truncate">
                  {confirmAction.remote.url}
                </span>
              </div>
            </div>

            <p id="remote-confirm-desc" className="sp-confirm-desc">
              {confirmAction.kind === "clear-creds"
                ? isZh
                  ? "此操作会删除本机为该上游保存的 API 密钥、授权令牌及端到端加密口令，不会删除云端已备份的数据。下次同步前需在「编辑」中重新输入凭据。"
                  : "This clears locally saved API keys, OAuth tokens, and the E2EE passphrase for this remote without touching cloud backups. Re-enter credentials under Edit before syncing again."
                : isZh
                  ? "仅从本机 Huma 解除挂载并停止同步至该上游，不会删除云端对象或历史备份。你可以随时重新挂载同一存储位置。"
                  : "This unmounts the remote from Huma on this device and stops syncing to it without deleting any cloud objects or backup history. You can reconnect it anytime."}
            </p>

            <div className="sp-confirm-actions">
              <button
                type="button"
                className="btn mg-btn-surface chrome"
                disabled={busyRemote === confirmAction.remote.name}
                onClick={() => setConfirmAction(null)}
              >
                {tr.remotes.wizardCancel}
              </button>
              <button
                type="button"
                className="btn btn-danger-solid chrome"
                disabled={busyRemote === confirmAction.remote.name}
                onClick={() => void handleConfirmDestructiveAction()}
              >
                {busyRemote === confirmAction.remote.name ? (
                  <>
                    <IconSync size={12} className="spin" />
                    <span>{isZh ? "处理中…" : "Working…"}</span>
                  </>
                ) : confirmAction.kind === "clear-creds" ? (
                  isZh ? (
                    "确认清除凭据"
                  ) : (
                    "Clear Credentials"
                  )
                ) : isZh ? (
                  "确认移除上游"
                ) : (
                  "Remove Remote"
                )}
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
