import { useCallback, useEffect, useRef, useState } from "react";
import { QuotaDonutRing } from "../components/EditorialVisuals.tsx";
import {
  IconAlert,
  IconBranch,
  IconCheck,
  IconChevronDown,
  IconChevronRight,
  IconChevronUp,
  IconCloudDownload,
  IconCloudflare,
  IconEnterpriseServer,
  IconFolder,
  IconGoogleDrive,
  IconLocalFolderColor,
  IconLock,
  IconOssCloud,
  IconPlus,
  IconRclone,
  IconS3Bucket,
  IconShieldCheck,
  IconSliders,
  IconSync,
  IconWebDavNas,
  IconX,
} from "../components/Icons.tsx";
import {
  buildGdriveRemoteUrl,
  parseGdriveRemoteUrl,
  parseGoogleOAuthClientJson,
} from "../lib/gdrive.ts";
import { formatRelativeTime, type TranslationBundle } from "../lib/i18n.ts";
import { formatIpcError, humaApi, stripAnsi } from "../lib/ipc.ts";
import {
  DEFAULT_GDRIVE_FREE_QUOTA_POLICY,
  DEFAULT_R2_FREE_QUOTA_POLICY,
  draftToQuotaPolicy,
  fetchRemoteQuotaCached,
  formatQuotaBytes,
  getCachedRemoteQuota,
  getCachedRemoteQuotasSnapshot,
  getQuotaMeterSummary,
  invalidateCachedRemoteQuota,
  isEnterpriseServerRemote,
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
  CompactRemoteResult,
  ConfiguredRemote,
  DaemonStatusReport,
  EncTier,
  GcRemoteResult,
  HydrationMode,
  Locale,
  RemoteProvider,
  RemoteQuotaPreset,
  RemoteQuotaReport,
  ToolAvailability,
  UploadProgressReport,
  UpsertRemoteRequest,
} from "../lib/types.ts";

interface RemotesViewProps {
  remotes: ConfiguredRemote[];
  tools: ToolAvailability | null;
  daemon?: DaemonStatusReport | null;
  syncingRemoteName?: string | null;
  cachedQuotas?: Record<string, RemoteQuotaReport>;
  locale: Locale;
  tr: TranslationBundle;
  onRefreshRemotes: () => Promise<void>;
  onSyncRemote: (remoteName: string) => Promise<void>;
  onQuotaUpdated?: (remoteName: string, report: RemoteQuotaReport) => void;
  onNotify: (msg: string, tone?: "info" | "success" | "error") => void;
}

type WizardProviderCardId =
  | "cloudflare-r2"
  | "gdrive"
  | "s3"
  | "oss"
  | "huma-server"
  | "webdav"
  | "local-folder"
  | "rclone";

const WIZARD_PROVIDER_CARDS: readonly WizardProviderCardId[] = [
  "cloudflare-r2",
  "gdrive",
  "s3",
  "oss",
  "huma-server",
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
    case "huma-server":
      return <IconEnterpriseServer size={size} />;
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
        : provider === "huma-server"
          ? "enterprise"
          : provider === "oss"
            ? "oss"
            : "remote";
  if (!taken.has(base)) return base;
  let idx = 2;
  while (taken.has(`${base}-${idx}`)) idx += 1;
  return `${base}-${idx}`;
}

interface WizardFormState {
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
  enterpriseUrl: string;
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
}

function emptyWizard(): WizardFormState {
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
    enterpriseUrl: "https://huma.corp.example",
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

function wizardFromRemote(remote: ConfiguredRemote): WizardFormState {
  const base = emptyWizard();
  base.mode = "edit";
  base.provider = remote.providerHint;
  base.name = remote.name;
  base.endpoint = remote.endpoint ?? "";
  base.region = remote.region ?? (remote.providerHint === "r2" ? "auto" : "us-east-1");
  base.accountId = remote.accountId ?? "";
  base.hydrationMode = remote.hydrationMode ?? "on-demand";
  base.encTier =
    remote.encTier ??
    (remote.providerHint === "huma-server"
      ? "enterprise-kms"
      : remote.hasEncryptionPassphrase
        ? "e2ee-passphrase"
        : "none");
  base.setAsDefault = remote.isDefault;
  base.enableR2FreeQuota = remote.quota?.preset === "r2-free";
  base.enableGdriveFreeQuota = remote.quota?.preset === "gdrive-free";

  if (remote.providerHint === "r2") {
    const parsed = parseBucketAndPrefix(remote.url, "r2://");
    base.bucket = parsed.bucket;
    base.prefix = parsed.prefix;
  } else if (remote.providerHint === "cf-r2") {
    const parsed = parseBucketAndPrefix(remote.url, "cf-r2://");
    base.bucket = parsed.bucket;
    base.prefix = parsed.prefix;
  } else if (remote.providerHint === "gdrive" || remote.kind === "gdrive") {
    const parsed = parseGdriveRemoteUrl(remote.url);
    base.provider = "gdrive";
    base.gdriveAppData = parsed.appData;
    base.gdriveFolder = parsed.folder;
    base.gdriveAuthMode = "oauth";
    base.gdriveRelogin = true;
  } else if (remote.providerHint === "s3") {
    const parsed = parseBucketAndPrefix(remote.url, "s3://");
    base.bucket = parsed.bucket;
    base.prefix = parsed.prefix;
  } else if (remote.providerHint === "oss" || remote.kind === "oss") {
    const parsed = parseBucketAndPrefix(remote.url, "oss://");
    base.provider = "oss";
    base.bucket = parsed.bucket;
    base.prefix = parsed.prefix;
  } else if (remote.providerHint === "huma-server" || remote.kind === "huma-server") {
    base.provider = "huma-server";
    base.enterpriseUrl = remote.url.replace(/^huma-server:\/\//i, "https://");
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

function buildRemoteUrl(form: WizardFormState): string {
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
    case "huma-server": {
      const raw = form.enterpriseUrl.trim();
      if (/^huma-server:\/\//i.test(raw)) return raw;
      if (/^https?:\/\//i.test(raw)) return raw;
      return raw ? `https://${raw}` : "https://huma.corp.example";
    }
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

export function RemotesView({
  remotes,
  tools,
  daemon = null,
  syncingRemoteName = null,
  cachedQuotas,
  locale,
  tr,
  onRefreshRemotes,
  onSyncRemote,
  onQuotaUpdated,
  onNotify,
}: RemotesViewProps) {
  const [wizardOpen, setWizardOpen] = useState(false);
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

  // Per-remote storage quota & explicit v2 Compact / 7-Day GC drawer state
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
  const [compactResults, setCompactResults] = useState<Record<string, CompactRemoteResult>>({});
  const [gcResults, setGcResults] = useState<Record<string, GcRemoteResult>>({});
  const [gcGraceDaysMap, setGcGraceDaysMap] = useState<Record<string, number>>({});
  const [gcPruneWalsMap, setGcPruneWalsMap] = useState<Record<string, boolean>>({});
  const [gcPruneChunksMap, setGcPruneChunksMap] = useState<Record<string, boolean>>({});
  const [compactBusy, setCompactBusy] = useState<{ name: string; dryRun: boolean } | null>(null);
  const [gcBusy, setGcBusy] = useState<{ name: string; dryRun: boolean } | null>(null);
  const requestedQuotasRef = useRef<Set<string>>(new Set());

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

  const toggleQuotaDrawer = (remote: ConfiguredRemote) => {
    if (expandedQuotaRemote === remote.name) {
      setExpandedQuotaRemote(null);
      return;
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

  const handleCompactRemote = async (remote: ConfiguredRemote, dryRun: boolean) => {
    if (isEnterpriseServerRemote(remote)) {
      onNotify(tr.maintenance.enterpriseManagedNote, "info");
      return;
    }
    setCompactBusy({ name: remote.name, dryRun });
    try {
      const result = await humaApi.compactRemote({
        remoteName: remote.name,
        dryRun,
      });
      setCompactResults((prev) => ({ ...prev, [remote.name]: result }));
      if (!dryRun) {
        await loadQuota(remote.name, { forceRefresh: true });
        onNotify(
          result.walSegmentsCompacted > 0 && result.epochId
            ? tr.maintenance.compactDoneResult(
                result.epochId,
                result.walSegmentsCompacted,
                result.eventsCompacted,
                formatQuotaBytes(result.bytesWritten),
              )
            : tr.maintenance.compactNothingNote,
          "success",
        );
      }
    } catch (err) {
      onNotify(formatIpcError(err), "error");
    } finally {
      setCompactBusy(null);
    }
  };

  const handleGcRemote = async (remote: ConfiguredRemote, dryRun: boolean) => {
    if (isEnterpriseServerRemote(remote)) {
      onNotify(tr.maintenance.enterpriseManagedNote, "info");
      return;
    }
    const graceDays = Math.max(1, Math.min(365, Math.round(gcGraceDaysMap[remote.name] ?? 7)));
    const pruneOldWals = gcPruneWalsMap[remote.name] ?? true;
    const pruneOrphanChunks = gcPruneChunksMap[remote.name] ?? true;
    setGcBusy({ name: remote.name, dryRun });
    try {
      const result = await humaApi.gcRemote({
        remoteName: remote.name,
        dryRun,
        graceDays,
        pruneOldWals,
        pruneOrphanChunks,
      });
      setGcResults((prev) => ({ ...prev, [remote.name]: result }));
      if (!dryRun) {
        await loadQuota(remote.name, { forceRefresh: true });
        onNotify(
          tr.maintenance.gcDoneResult(
            result.walsDeleted,
            result.chunksDeleted,
            formatQuotaBytes(result.bytesReclaimed),
            result.skippedWithinGrace,
          ),
          "success",
        );
      }
    } catch (err) {
      onNotify(formatIpcError(err), "error");
    } finally {
      setGcBusy(null);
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

  const openAddWizard = () => {
    const next = emptyWizard();
    next.name = defaultRemoteNameForProvider(remotes, next.provider);
    next.setAsDefault = remotes.length === 0;
    setForm(next);
    setWizardError(null);
    setAdvancedGdriveOpen(false);
    resetGdriveJsonHelper(false);
    setWizardOpen(true);
  };

  const openEditWizard = (remote: ConfiguredRemote) => {
    if (remote.providerHint === "git-remote") return;
    setForm(wizardFromRemote(remote));
    setWizardError(null);
    setAdvancedGdriveOpen(false);
    resetGdriveJsonHelper(false);
    setWizardOpen(true);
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
    const remoteName = form.name.trim() || defaultRemoteNameForProvider(remotes, form.provider);
    setSaving(true);
    setWizardError(null);
    try {
      let successToast = tr.toasts.remoteSaved(remoteName);

      if (form.provider === "cf-r2" && form.mode === "add") {
        await humaApi.mountCloudflareOauth({
          bucket: form.bucket.trim() || "huma-storage",
          prefix: form.prefix.trim() || undefined,
          remoteName,
          passphrase: form.passphrase.trim() || undefined,
          pullAfter: false,
          quota: form.enableR2FreeQuota ? DEFAULT_R2_FREE_QUOTA_POLICY : undefined,
        });
      } else if (form.provider === "gdrive" && form.gdriveAuthMode === "oauth") {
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
        if (form.setAsDefault && !res.remote?.isDefault) {
          await humaApi.setDefaultRemote(remoteName);
        }
        const cleanMsg = stripAnsi(res.message || "").trim();
        if (cleanMsg) {
          successToast = cleanMsg;
        }
      } else {
        const computedEndpoint =
          form.provider === "r2"
            ? form.endpoint.trim() ||
              (form.accountId.trim()
                ? `https://${form.accountId.trim()}.r2.cloudflarestorage.com`
                : undefined)
            : form.endpoint.trim() || undefined;

        const resolvedEncTier: EncTier =
          form.provider === "huma-server"
            ? form.encTier
            : form.clearEncryption
              ? "none"
              : form.passphrase.trim()
                ? "e2ee-passphrase"
                : form.mode === "edit" && form.encTier !== "none"
                  ? form.encTier
                  : "none";

        const req: UpsertRemoteRequest = {
          name: remoteName,
          mode: form.mode,
          provider: form.provider,
          url: buildRemoteUrl(form),
          setAsDefault: form.setAsDefault,
          endpoint: computedEndpoint,
          region:
            form.provider === "s3" || form.provider === "r2" || form.provider === "oss"
              ? form.region.trim() || undefined
              : undefined,
          accountId: form.provider === "r2" ? form.accountId.trim() || undefined : undefined,
          accessKeyId:
            form.provider === "r2" || form.provider === "s3" || form.provider === "oss"
              ? form.accessKeyId.trim() || undefined
              : undefined,
          secretAccessKey:
            form.provider === "r2" || form.provider === "s3" || form.provider === "oss"
              ? form.secretAccessKey.trim() || undefined
              : undefined,
          sessionToken:
            form.provider === "s3" ? form.sessionToken.trim() || undefined : undefined,
          username:
            form.provider === "webdav" && form.webdavAuthMode === "basic"
              ? form.username.trim() || undefined
              : undefined,
          password:
            form.provider === "webdav" && form.webdavAuthMode === "basic"
              ? form.password.trim() || undefined
              : undefined,
          bearerToken:
            (form.provider === "webdav" && form.webdavAuthMode === "bearer") ||
            form.provider === "huma-server"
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
            form.provider !== "git-remote" &&
            resolvedEncTier !== "enterprise-kms" &&
            !form.clearEncryption
              ? form.passphrase.trim() || undefined
              : undefined,
          clearEncryption: form.clearEncryption || undefined,
          hydrationMode: form.hydrationMode,
          encTier: resolvedEncTier,
          initLocalBareRepo: form.provider === "local-folder" ? true : undefined,
          quota:
            form.mode === "add" &&
            (form.provider === "r2" || form.provider === "cf-r2") &&
            form.enableR2FreeQuota
              ? DEFAULT_R2_FREE_QUOTA_POLICY
              : form.mode === "add" &&
                  form.provider === "gdrive" &&
                  form.enableGdriveFreeQuota
                ? DEFAULT_GDRIVE_FREE_QUOTA_POLICY
                : undefined,
        };
        await humaApi.upsertRemote(req);
      }

      await onRefreshRemotes();
      if (
        form.provider === "r2" ||
        form.provider === "cf-r2" ||
        form.provider === "gdrive" ||
        form.provider === "s3" ||
        form.provider === "oss" ||
        form.provider === "huma-server" ||
        form.provider === "webdav" ||
        form.provider === "local-folder" ||
        form.provider === "rclone"
      ) {
        requestedQuotasRef.current.add(remoteName);
        void loadQuota(remoteName, { forceRefresh: true });
      }
      setWizardOpen(false);
      onNotify(successToast, "success");
    } catch (err) {
      const cleanErr = formatIpcError(err);
      setWizardError(cleanErr);
      onNotify(cleanErr, "error");
    } finally {
      setSaving(false);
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

  const handleRemove = async (name: string) => {
    setBusyRemote(name);
    try {
      await humaApi.removeRemote(name);
      invalidateCachedRemoteQuota(name);
      await onRefreshRemotes();
      onNotify(tr.toasts.remoteRemoved(name), "info");
    } catch (err) {
      onNotify(formatIpcError(err), "error");
    } finally {
      setBusyRemote(null);
    }
  };

  return (
    <div className="page-scroll">
      <div className="page-wrap narrow">
        <div className="page-header">
          <div>
            <h1 className="page-title">{tr.remotes.title}</h1>
            <p className="page-subtitle">{tr.remotes.subtitle}</p>
          </div>
          <button
            type="button"
            className="btn btn-primary chrome"
            onClick={() => (wizardOpen ? setWizardOpen(false) : openAddWizard())}
          >
            <IconPlus size={13} />
            <span>{tr.remotes.addBtn}</span>
          </button>
        </div>

        {/* Guided Mount Destination Wizard */}
        {wizardOpen && (
          <form className="list" style={{ padding: "16px 18px" }} onSubmit={handleSave}>
            <div style={{ display: "flex", flexDirection: "column", gap: 14 }}>
              <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: 10 }}>
                <h2 style={{ margin: 0, fontSize: 14, fontWeight: 600 }}>
                  {form.mode === "edit" ? tr.remotes.wizardTitleEdit : tr.remotes.wizardTitleAdd}
                </h2>
                <button
                  type="button"
                  className="btn btn-sm btn-ghost chrome"
                  onClick={() => setWizardOpen(false)}
                >
                  {tr.remotes.wizardCancel}
                </button>
              </div>

              {/* Visual Provider Card Grid (Symmetrical 4x2 Official Brand Bento) */}
              <div style={{ display: "flex", flexDirection: "column", gap: 7 }}>
                <span className="field-label">{tr.remotes.providerLabel}</span>
                <div className="provider-card-grid" role="radiogroup" aria-label={tr.remotes.providerLabel}>
                  {WIZARD_PROVIDER_CARDS.map((cardId) => {
                    const active =
                      cardId === "cloudflare-r2"
                        ? form.provider === "cf-r2" || form.provider === "r2"
                        : form.provider === cardId;
                    const badge =
                      cardId === "gdrive"
                        ? { label: tr.remotes.providerBadgeGdriveFree, tone: "pill-green" }
                        : cardId === "cloudflare-r2"
                          ? { label: tr.remotes.providerBadgeR2Free, tone: "" }
                          : cardId === "huma-server"
                            ? { label: tr.remotes.providerBadgeEnterprise, tone: "pill-accent" }
                            : null;
                    const cardLabel =
                      cardId === "cloudflare-r2"
                        ? tr.remotes.providerCardR2
                        : cardId === "oss"
                          ? tr.remotes.providerCardOss
                          : cardId === "huma-server"
                            ? tr.remotes.providerCardEnterprise
                            : tr.remotes.providers[cardId];
                    return (
                      <button
                        key={cardId}
                        type="button"
                        role="radio"
                        aria-checked={active}
                        className={`provider-card chrome ${active ? "active" : ""}`}
                        onClick={() => {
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
                              encTier:
                                targetProvider === "huma-server"
                                  ? "enterprise-kms"
                                  : prev.encTier === "enterprise-kms"
                                    ? "e2ee-passphrase"
                                    : prev.encTier,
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

              {/* Dynamic Form Fields per Provider */}
              <div className="form-grid">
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

                {form.provider === "gdrive" && (
                  <>
                    {!form.gdriveAppData && (
                      <label className="field">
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

                      <code className="mono gdrive-url-code selectable">
                        {buildGdriveRemoteUrl(form.gdriveFolder, form.gdriveAppData)}
                      </code>
                    </div>

                    {tools === null || tools.rclone || tools.gdriveOauthReady ? (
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

                {form.provider === "huma-server" && (
                  <>
                    <label className="field">
                      <span className="field-label">{tr.remotes.enterpriseUrlLabel}</span>
                      <input
                        className="input mono"
                        value={form.enterpriseUrl}
                        onChange={(e) =>
                          setForm((p) => ({ ...p, enterpriseUrl: e.target.value }))
                        }
                        placeholder={tr.remotes.enterpriseUrlPlaceholder}
                        required
                      />
                    </label>
                    <label className="field span-2">
                      <span className="field-label">{tr.remotes.enterpriseTokenLabel}</span>
                      <input
                        type="password"
                        className="input mono"
                        value={form.bearerToken}
                        onChange={(e) => setForm((p) => ({ ...p, bearerToken: e.target.value }))}
                        placeholder={
                          form.mode === "edit"
                            ? tr.remotes.keepSecretPlaceholder
                            : "huma_ent_••••••••••••••••"
                        }
                      />
                    </label>
                    <div className="span-2 gdrive-status-hint">
                      <IconEnterpriseServer size={15} />
                      <span>{tr.remotes.enterpriseHint}</span>
                    </div>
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
                    <span style={{ fontSize: 11.5, color: "var(--muted)" }}>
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
                  <div style={{ width: "100%", fontSize: 11.5, color: "var(--muted)" }}>
                    {form.hydrationMode === "on-demand"
                      ? tr.remotes.hydrationOnDemandHint
                      : tr.remotes.hydrationEagerHint}
                  </div>
                </div>

                {form.provider === "huma-server" && (
                  <div className="span-2 gdrive-controls-row">
                    <div className="gdrive-control-group" style={{ flex: 1, justifyContent: "space-between" }}>
                      <span className="field-label">
                        <IconShieldCheck size={12} />
                        <span>{tr.remotes.encTierLabel}</span>
                      </span>
                      <div
                        className="segmented chrome"
                        role="radiogroup"
                        aria-label={tr.remotes.encTierLabel}
                      >
                        <button
                          type="button"
                          role="radio"
                          aria-checked={form.encTier === "enterprise-kms"}
                          className={`seg-btn ${form.encTier === "enterprise-kms" ? "active" : ""}`}
                          onClick={() => setForm((p) => ({ ...p, encTier: "enterprise-kms" }))}
                        >
                          {tr.remotes.encTierEnterpriseKms}
                        </button>
                        <button
                          type="button"
                          role="radio"
                          aria-checked={form.encTier === "e2ee-passphrase"}
                          className={`seg-btn ${form.encTier === "e2ee-passphrase" ? "active" : ""}`}
                          onClick={() => setForm((p) => ({ ...p, encTier: "e2ee-passphrase" }))}
                        >
                          {tr.remotes.encTierE2eePassphrase}
                        </button>
                      </div>
                    </div>
                    {form.encTier === "enterprise-kms" && (
                      <div style={{ width: "100%", fontSize: 11.5, color: "var(--muted)" }}>
                        {tr.remotes.encTierKmsHint}
                      </div>
                    )}
                  </div>
                )}

                {!(form.provider === "huma-server" && form.encTier === "enterprise-kms") && (
                  <label className="field span-2">
                    <span className="field-label">
                      <IconLock size={11} />
                      <span>{tr.remotes.e2eeLabel}</span>
                    </span>
                    <input
                      type="password"
                      className="input"
                      value={form.passphrase}
                      disabled={
                        form.clearEncryption &&
                        !(form.provider === "gdrive" && form.gdriveAuthMode === "oauth")
                      }
                      onChange={(e) => setForm((p) => ({ ...p, passphrase: e.target.value }))}
                      placeholder={tr.remotes.e2eePlaceholder}
                    />
                    {form.mode === "edit" &&
                      !(form.provider === "gdrive" && form.gdriveAuthMode === "oauth") && (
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
                )}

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
                    <div style={{ fontSize: 11.5, color: "var(--muted)", paddingLeft: 23 }}>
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
                      <div style={{ fontSize: 11.5, color: "var(--muted)", paddingLeft: 23 }}>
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
                                      fontSize: 11.5,
                                      color:
                                        gdriveJsonStatus.state === "invalid"
                                          ? "var(--red)"
                                          : gdriveJsonStatus.state === "parsed"
                                            ? "var(--green)"
                                            : "var(--muted)",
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

                            {form.mode === "edit" && (
                              <div className="span-2">
                                <label className="checkbox-row">
                                  <input
                                    type="checkbox"
                                    checked={form.gdriveRelogin}
                                    onChange={(e) =>
                                      setForm((p) => ({ ...p, gdriveRelogin: e.target.checked }))
                                    }
                                  />
                                  <span>{tr.remotes.gdriveReloginCheck}</span>
                                </label>
                              </div>
                            )}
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
                            <div className="span-2" style={{ fontSize: 11.5, color: "var(--muted)" }}>
                              {tr.remotes.gdriveManualHint}
                            </div>
                          </div>
                        )}
                      </div>
                    )}
                  </div>
                )}
              </div>

              {saving && form.provider === "gdrive" && form.gdriveAuthMode === "oauth" && (
                <div className="notice-box notice-neutral" role="status">
                  <IconSync size={14} className="spin" />
                  <div style={{ display: "flex", flexDirection: "column", gap: 2 }}>
                    <span style={{ fontWeight: 580, color: "var(--fg)" }}>
                      {tr.remotes.gdriveOauthWaiting}
                    </span>
                    <span style={{ fontSize: 11.5, color: "var(--muted)" }}>
                      {tr.remotes.gdriveOauthWaitingHint}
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
                    onClick={() => setWizardOpen(false)}
                  >
                    {tr.remotes.wizardCancel}
                  </button>
                  <button
                    type="submit"
                    className="btn btn-primary chrome"
                    disabled={saving}
                  >
                    {saving && form.provider === "gdrive" && form.gdriveAuthMode === "oauth" ? (
                      <>
                        <IconSync size={13} className="spin" />
                        <span>{tr.remotes.gdriveOauthWaiting}</span>
                      </>
                    ) : saving ? (
                      tr.remotes.wizardUpdating
                    ) : form.provider === "gdrive" && form.gdriveAuthMode === "oauth" ? (
                      <>
                        <IconGoogleDrive size={14} />
                        <span>{tr.remotes.gdriveOauthAction}</span>
                      </>
                    ) : form.provider === "cf-r2" && form.mode === "add" ? (
                      <>
                        <IconCloudflare size={15} />
                        <span>{tr.remotes.oauthAction}</span>
                      </>
                    ) : (
                      tr.remotes.wizardSave
                    )}
                  </button>
                </div>
              </div>
            </div>
          </form>
        )}

        {/* Configured Remotes Grouped List */}
        <div className="list">
          {remotes.length === 0 ? (
            <div className="empty-state">
              <div className="empty-state-title">{tr.remotes.emptyTitle}</div>
              <div className="empty-state-desc">{tr.remotes.emptyDesc}</div>
              <button
                type="button"
                className="btn btn-primary btn-sm"
                style={{ marginTop: 8 }}
                onClick={openAddWizard}
              >
                <IconPlus size={13} />
                <span>{tr.remotes.addBtn}</span>
              </button>
            </div>
          ) : (
            remotes.map((r) => {
              const quotaSupported = isQuotaSupportedRemote(r);
              const enterpriseRemote = isEnterpriseServerRemote(r);
              const modeAMaintenance = supportsModeAMaintenance(r);
              const gdriveRemote = isGdriveRemote(r);
              const report = quotas[r.name] ?? null;
              const isLoadingQuota = Boolean(loadingQuotas[r.name]);
              const quotaErr = quotaErrors[r.name] ?? null;
              const isExpanded = expandedQuotaRemote === r.name;
              const meter = report && report.supported ? getQuotaMeterSummary(report) : null;
              const draft =
                drafts[r.name] ??
                quotaPolicyToDraft(report?.policy ?? r.quota, defaultFreePresetForRemote(r, report));
              const isSavingPolicy = savingQuotaRemote === r.name;

              const compactRes = compactResults[r.name] ?? null;
              const gcRes = gcResults[r.name] ?? null;
              const gcGraceDays = gcGraceDaysMap[r.name] ?? 7;
              const gcPruneWals = gcPruneWalsMap[r.name] ?? true;
              const gcPruneChunks = gcPruneChunksMap[r.name] ?? true;
              const isCompactDryRunning = compactBusy?.name === r.name && compactBusy.dryRun;
              const isCompactRunning = compactBusy?.name === r.name && !compactBusy.dryRun;
              const isGcDryRunning = gcBusy?.name === r.name && gcBusy.dryRun;
              const isGcRunning = gcBusy?.name === r.name && !gcBusy.dryRun;
              const anyMaintBusy = compactBusy?.name === r.name || gcBusy?.name === r.name;
              const canConfirmCompact = Boolean(
                compactRes && compactRes.dryRun && compactRes.walSegmentsCompacted > 0,
              );
              const canConfirmGc = Boolean(
                gcRes &&
                  gcRes.dryRun &&
                  (gcRes.walsDeleted > 0 || gcRes.chunksDeleted > 0 || gcRes.bytesReclaimed > 0),
              );

              const gdriveCapacity = gdriveRemote ? resolveGoogleDriveCapacity(report) : null;
              const isGdriveFreeTier = Boolean(
                report?.freeTier?.provider === "google-drive" || gdriveCapacity?.isFreeTier,
              );
              const showCapacityPill = Boolean(
                report?.freeTier ||
                  (gdriveRemote &&
                    gdriveCapacity &&
                    (gdriveCapacity.formattedTotal || gdriveCapacity.unlimited)),
              );
              const freeTierBadgeLabel = gdriveRemote
                ? gdriveCapacity?.unlimited
                  ? tr.quota.gdriveUnlimitedBadge
                  : gdriveCapacity?.isFreeTier
                    ? tr.quota.gdriveFreeBadge
                    : gdriveCapacity?.formattedTotal
                      ? tr.quota.gdriveStorageBadge(gdriveCapacity.formattedTotal)
                      : tr.quota.gdriveGenericBadge
                : tr.quota.r2FreeBadge;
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

              const encTierLabel =
                r.encTier === "enterprise-kms"
                  ? tr.remotes.encTierEnterpriseKms
                  : r.encTier === "e2ee-x25519"
                    ? tr.remotes.encTierE2eeX25519
                    : r.hasEncryptionPassphrase || r.encTier === "e2ee-passphrase"
                      ? tr.remotes.e2eeBadge
                      : null;
              const hydrationMode = r.hydrationMode ?? "on-demand";
              const hasPackfiles = Boolean(
                report &&
                  ((report.packfileCount ?? 0) > 0 || (report.packfilesBytes ?? 0) > 0),
              );
              const hasV2Breakdown = Boolean(
                report &&
                  (hasPackfiles ||
                    report.packsBytes !== undefined ||
                    report.chunksBytes !== undefined ||
                    report.walsBytes !== undefined),
              );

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

              return (
                <div key={r.name} className="remote-entry">
                  <div className="remote-entry-head" style={{ flexWrap: "wrap" }}>
                    <div
                      style={{
                        minWidth: 0,
                        flex: 1,
                        display: "flex",
                        flexDirection: "column",
                        gap: 4,
                      }}
                    >
                      <div style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: 6 }}>
                        <span style={{ fontSize: 13.5, fontWeight: 600 }}>{r.name}</span>
                        <span className="tag-chip">
                          {renderProviderIcon(gdriveRemote ? "gdrive" : r.providerHint, 13)}
                          <span>{tr.remotes.providers[r.providerHint] ?? r.kind}</span>
                        </span>
                        {r.isDefault && (
                          <span className="pill pill-accent">{tr.remotes.defaultBadge}</span>
                        )}
                        {encTierLabel ? (
                          <span className="pill pill-green">
                            <IconLock size={11} />
                            <span>{encTierLabel}</span>
                          </span>
                        ) : r.providerHint === "git-remote" ? (
                          <span className="pill">{tr.remotes.plainGitBadge}</span>
                        ) : null}
                        <span className="pill" title={tr.remotes.hydrationModeLabel}>
                          <IconCloudDownload size={10} />
                          <span>
                            {hydrationMode === "eager"
                              ? tr.remotes.hydrationBadgeEager
                              : tr.remotes.hydrationBadgeLazy}
                          </span>
                        </span>
                        {r.hasStoredCredentials && (
                          <span className="pill">{tr.remotes.credsStored}</span>
                        )}
                      </div>

                      <div
                        className="mono selectable truncate"
                        style={{ fontSize: 12, color: "var(--muted)" }}
                        title={r.url}
                      >
                        {r.url}
                        {r.endpoint ? ` · ${r.endpoint}` : ""}
                      </div>

                      <div className="tabular" style={{ fontSize: 11.5, color: "var(--muted)" }}>
                        {tr.daemon.lastUpload}: {formatRelativeTime(r.updatedAt, locale)}
                      </div>
                    </div>

                    <div
                      style={{
                        display: "flex",
                        flexWrap: "wrap",
                        alignItems: "center",
                        gap: 6,
                        flexShrink: 0,
                      }}
                    >
                      {quotaSupported && (
                        <button
                          type="button"
                          className={`btn btn-sm chrome ${isExpanded ? "btn-active-soft" : ""}`}
                          onClick={() => toggleQuotaDrawer(r)}
                          aria-expanded={isExpanded}
                        >
                          <IconSliders size={11} />
                          <span>{tr.maintenance.toggleBtn}</span>
                        </button>
                      )}
                      <button
                        type="button"
                        className="btn btn-sm chrome"
                        onClick={() => handleTest(r.name)}
                        disabled={testingName === r.name || busyRemote === r.name}
                      >
                        {testingName === r.name ? tr.remotes.testing : tr.remotes.testConn}
                      </button>
                      {!r.isDefault && (
                        <button
                          type="button"
                          className="btn btn-sm chrome"
                          onClick={() => handleSetDefault(r.name)}
                          disabled={busyRemote === r.name}
                        >
                          {tr.remotes.setDefault}
                        </button>
                      )}
                      <button
                        type="button"
                        className="btn btn-sm chrome"
                        onClick={() => void onSyncRemote(r.name)}
                        disabled={busyRemote === r.name || isSyncingThis}
                      >
                        {isSyncingThis && <IconSync size={12} className="spin" />}
                        <span>{isSyncingThis ? tr.remotes.syncing : tr.remotes.syncThis}</span>
                      </button>
                      {r.providerHint !== "git-remote" && (
                        <button
                          type="button"
                          className="btn btn-sm chrome"
                          onClick={() => openEditWizard(r)}
                          disabled={busyRemote === r.name}
                        >
                          {tr.remotes.edit}
                        </button>
                      )}
                      {(r.hasStoredCredentials || r.hasEncryptionPassphrase) && (
                        <button
                          type="button"
                          className="btn btn-sm chrome"
                          onClick={() => handleClearCreds(r.name)}
                          disabled={busyRemote === r.name}
                        >
                          {tr.remotes.clearCreds}
                        </button>
                      )}
                      <button
                        type="button"
                        className="btn btn-sm btn-danger chrome"
                        onClick={() => handleRemove(r.name)}
                        disabled={busyRemote === r.name}
                      >
                        {tr.remotes.remove}
                      </button>
                    </div>
                  </div>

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

                  {/* Live Storage Usage & Real Capacity Meter (R2 10 GB / Google Drive 30 TB & Unlimited) */}
                  {quotaSupported && enterpriseRemote && (
                    <div className="quota-strip">
                      <div className="quota-strip-head">
                        <div className="quota-strip-title-row">
                          <IconEnterpriseServer size={14} />
                          <span className="pill">{tr.maintenance.enterpriseManagedBadge}</span>
                          <span style={{ fontSize: 11.5, color: "var(--muted)" }}>
                            {tr.maintenance.enterpriseManagedNote}
                          </span>
                        </div>
                      </div>
                    </div>
                  )}

                  {quotaSupported && !enterpriseRemote && (
                    <div className="quota-strip">
                      <div className="quota-strip-head">
                        <div className="quota-strip-title-row">
                          <QuotaDonutRing
                            percent={meter?.displayPercent ?? null}
                            tone={meter?.tone}
                            size={24}
                            strokeWidth={3.4}
                          />
                          <span className="quota-strip-label">{tr.quota.usageLabel}</span>
                          {meter && report ? (
                            <>
                              <span
                                className={`mono tabular quota-usage-val ${
                                  meter.tone === "danger"
                                    ? "tone-danger"
                                    : meter.tone === "warn"
                                      ? "tone-warn"
                                      : ""
                                }`}
                              >
                                {meter.compactLabel}
                              </span>
                              {meter.displayPercent !== null && (
                                <span className="mono tabular quota-pct-muted">
                                  {meter.displayPercent.toFixed(1)}%
                                </span>
                              )}
                              {showCapacityPill && (
                                <span
                                  className="pill tabular"
                                  title={freeTierContextLabel ?? undefined}
                                >
                                  {(isGdriveFreeTier || gdriveRemote) && (
                                    <IconGoogleDrive size={11} />
                                  )}
                                  <span>{freeTierBadgeLabel}</span>
                                </span>
                              )}
                              {report.overCap ? (
                                <span className="pill pill-red">{tr.quota.overCapBadge}</span>
                              ) : report.overWarning ? (
                                <span className="pill pill-amber">{tr.quota.warnBadge}</span>
                              ) : !meter.hasCap && !showCapacityPill ? (
                                <span className="pill">{tr.quota.unlimitedLabel}</span>
                              ) : null}
                            </>
                          ) : isLoadingQuota ? (
                            <span style={{ fontSize: 11.5, color: "var(--muted)" }}>
                              {tr.quota.loading}
                            </span>
                          ) : quotaErr ? (
                            <span style={{ fontSize: 11.5, color: "var(--muted)" }} title={quotaErr}>
                              {tr.quota.loadError}
                            </span>
                          ) : null}
                        </div>

                        <button
                          type="button"
                          className="icon-btn plain chrome"
                          title={tr.quota.refresh}
                          aria-label={tr.quota.refresh}
                          disabled={isLoadingQuota}
                          onClick={() => void loadQuota(r.name, { forceRefresh: true })}
                        >
                          <IconSync size={12} className={isLoadingQuota ? "spin" : undefined} />
                        </button>
                      </div>

                      {meter && report && (
                        <>
                          {meter.capBytes !== null && (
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

                          <div className="quota-breakdown tabular">
                            {hasV2Breakdown ? (
                              <>
                                {hasPackfiles && (
                                  <span>
                                    {tr.maintenance.packfilesLabel}:{" "}
                                    {report.packfileCount !== undefined && report.packfileCount > 0 ? (
                                      <>
                                        <strong className="mono">
                                          {tr.maintenance.packfilesCount(report.packfileCount)}
                                        </strong>{" "}
                                        <span style={{ color: "var(--muted)" }}>
                                          ({formatQuotaBytes(report.packfilesBytes ?? 0)})
                                        </span>
                                      </>
                                    ) : (
                                      <strong className="mono">
                                        {formatQuotaBytes(report.packfilesBytes ?? 0)}
                                      </strong>
                                    )}
                                  </span>
                                )}
                                {(!hasPackfiles || (report.packsBytes ?? 0) > 0) && (
                                  <>
                                    {hasPackfiles && (
                                      <span className="quota-sep" aria-hidden="true">
                                        ·
                                      </span>
                                    )}
                                    <span>
                                      {tr.maintenance.packsLabel}:{" "}
                                      <strong className="mono">
                                        {formatQuotaBytes(report.packsBytes ?? 0)}
                                      </strong>
                                    </span>
                                  </>
                                )}
                                {(!hasPackfiles || (report.chunksBytes ?? 0) > 0) && (
                                  <>
                                    <span className="quota-sep" aria-hidden="true">
                                      ·
                                    </span>
                                    <span>
                                      {tr.maintenance.chunksLabel}:{" "}
                                      <strong className="mono">
                                        {formatQuotaBytes(report.chunksBytes ?? 0)}
                                      </strong>
                                    </span>
                                  </>
                                )}
                                {(report.walsBytes !== undefined || report.walCount !== undefined) && (
                                  <>
                                    <span className="quota-sep" aria-hidden="true">
                                      ·
                                    </span>
                                    <span>
                                      {tr.maintenance.walsLabel}:{" "}
                                      <strong className="mono">
                                        {formatQuotaBytes(report.walsBytes ?? 0)}
                                      </strong>{" "}
                                      {report.walCount !== undefined && (
                                        <span style={{ color: "var(--muted)" }}>
                                          ({report.walCount})
                                        </span>
                                      )}
                                    </span>
                                  </>
                                )}
                                {report.epochCount !== undefined && (
                                  <>
                                    <span className="quota-sep" aria-hidden="true">
                                      ·
                                    </span>
                                    <span>
                                      {tr.maintenance.epochsLabel}:{" "}
                                      <strong className="mono">{report.epochCount}</strong>
                                    </span>
                                  </>
                                )}
                              </>
                            ) : (
                              <>
                                <span>
                                  {tr.quota.bundlesLabel}:{" "}
                                  <strong className="mono">
                                    {formatQuotaBytes(report.bundlesBytes)}
                                  </strong>{" "}
                                  <span style={{ color: "var(--muted)" }}>
                                    ({report.bundleCount})
                                  </span>
                                </span>
                                <span className="quota-sep" aria-hidden="true">
                                  ·
                                </span>
                                <span>
                                  {tr.quota.blobsLabel}:{" "}
                                  <strong className="mono">
                                    {formatQuotaBytes(report.blobsBytes)}
                                  </strong>{" "}
                                  <span style={{ color: "var(--muted)" }}>
                                    ({report.blobCount})
                                  </span>
                                </span>
                              </>
                            )}
                            {freeTierContextLabel && (
                              <>
                                <span className="quota-sep" aria-hidden="true">
                                  ·
                                </span>
                                <span style={{ color: "var(--muted)" }}>
                                  {freeTierContextLabel}
                                </span>
                              </>
                            )}
                          </div>
                        </>
                      )}
                    </div>
                  )}

                  {/* Expandable Quota Policy + Explicit Storage Maintenance (Compact & 7-Day GC) Drawer */}
                  {quotaSupported && isExpanded && (
                    <div className="quota-drawer">
                      {enterpriseRemote ? (
                        <div className="notice-box notice-neutral">
                          <IconEnterpriseServer size={15} />
                          <span>{tr.maintenance.enterpriseManagedNote}</span>
                        </div>
                      ) : (
                        <>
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
                                  disabled={isSavingPolicy || anyMaintBusy}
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
                                  disabled={isSavingPolicy || anyMaintBusy}
                                  onClick={() => void handleSaveQuotaPolicy(r)}
                                >
                                  {isSavingPolicy
                                    ? tr.quota.savingPolicy
                                    : tr.quota.savePolicyBtn}
                                </button>
                              </div>
                            )}
                          </div>

                          {/* Explicit Storage Maintenance (ADR-7: Compact & 7-Day GC with Mandatory Dry-Run) */}
                          {modeAMaintenance && (
                            <div className="maint-panel">
                              <div className="maint-header">
                                <span className="field-label">{tr.maintenance.heading}</span>
                              </div>
                              <div className="notice-box notice-neutral" style={{ fontSize: 12 }}>
                                <IconShieldCheck size={14} />
                                <span>{tr.maintenance.appendOnlyNotice}</span>
                              </div>

                              {/* 1. Compact WAL -> Immutable Epoch */}
                              <div className="maint-action-block">
                                <div className="maint-action-copy">
                                  <div style={{ fontWeight: 560, fontSize: 12.5 }}>
                                    {tr.maintenance.compactTitle}
                                  </div>
                                  <div style={{ fontSize: 11.5, color: "var(--muted)" }}>
                                    {tr.maintenance.compactDesc}
                                  </div>
                                </div>

                                <div className="maint-btn-row">
                                  <button
                                    type="button"
                                    className="btn btn-sm chrome"
                                    disabled={anyMaintBusy || isSavingPolicy}
                                    onClick={() => void handleCompactRemote(r, true)}
                                  >
                                    {isCompactDryRunning
                                      ? tr.quota.dryRunning
                                      : tr.maintenance.compactDryRunBtn}
                                  </button>
                                  <button
                                    type="button"
                                    className="btn btn-sm btn-primary chrome"
                                    disabled={!canConfirmCompact || anyMaintBusy || isSavingPolicy}
                                    onClick={() => void handleCompactRemote(r, false)}
                                  >
                                    {isCompactRunning
                                      ? tr.maintenance.compacting
                                      : tr.maintenance.compactConfirmBtn}
                                  </button>
                                  {!canConfirmCompact && !compactRes && (
                                    <span style={{ fontSize: 11.5, color: "var(--muted)" }}>
                                      {tr.maintenance.dryRunRequiredHint}
                                    </span>
                                  )}
                                </div>

                                {compactRes && (
                                  <div
                                    className={`notice-box ${
                                      compactRes.dryRun ? "quota-preview-box" : "notice-green"
                                    }`}
                                    style={{ fontSize: 12 }}
                                  >
                                    {compactRes.dryRun ? (
                                      <IconSliders size={13} />
                                    ) : (
                                      <IconCheck size={13} />
                                    )}
                                    <span className="tabular">
                                      {compactRes.walSegmentsCompacted === 0
                                        ? tr.maintenance.compactNothingNote
                                        : compactRes.dryRun
                                          ? tr.maintenance.compactPreviewResult(
                                              compactRes.walSegmentsCompacted,
                                              compactRes.eventsCompacted,
                                              formatQuotaBytes(compactRes.bytesWritten),
                                            )
                                          : tr.maintenance.compactDoneResult(
                                              compactRes.epochId ?? "epoch",
                                              compactRes.walSegmentsCompacted,
                                              compactRes.eventsCompacted,
                                              formatQuotaBytes(compactRes.bytesWritten),
                                            )}
                                    </span>
                                  </div>
                                )}
                              </div>

                              {/* 2. Garbage Collection (7-Day Safety Grace Period) */}
                              <div className="maint-action-block">
                                <div className="maint-action-copy">
                                  <div style={{ fontWeight: 560, fontSize: 12.5 }}>
                                    {tr.maintenance.gcTitle}
                                  </div>
                                  <div style={{ fontSize: 11.5, color: "var(--muted)" }}>
                                    {tr.maintenance.gcDesc}
                                  </div>
                                </div>

                                <div className="quota-inline-inputs">
                                  <label className="field" style={{ maxWidth: 165 }}>
                                    <span className="field-label">
                                      {tr.maintenance.gcGraceDaysLabel}
                                    </span>
                                    <input
                                      type="number"
                                      className="input input-sm mono tabular"
                                      min={1}
                                      max={365}
                                      value={gcGraceDays}
                                      onChange={(e) => {
                                        const val = Math.max(1, Number(e.target.value) || 7);
                                        setGcGraceDaysMap((prev) => ({ ...prev, [r.name]: val }));
                                        setGcResults((prev) => {
                                          const copy = { ...prev };
                                          delete copy[r.name];
                                          return copy;
                                        });
                                      }}
                                    />
                                  </label>
                                  <label className="checkbox-row">
                                    <input
                                      type="checkbox"
                                      checked={gcPruneWals}
                                      onChange={(e) => {
                                        setGcPruneWalsMap((prev) => ({
                                          ...prev,
                                          [r.name]: e.target.checked,
                                        }));
                                        setGcResults((prev) => {
                                          const copy = { ...prev };
                                          delete copy[r.name];
                                          return copy;
                                        });
                                      }}
                                    />
                                    <span>{tr.maintenance.gcPruneWals}</span>
                                  </label>
                                  <label className="checkbox-row">
                                    <input
                                      type="checkbox"
                                      checked={gcPruneChunks}
                                      onChange={(e) => {
                                        setGcPruneChunksMap((prev) => ({
                                          ...prev,
                                          [r.name]: e.target.checked,
                                        }));
                                        setGcResults((prev) => {
                                          const copy = { ...prev };
                                          delete copy[r.name];
                                          return copy;
                                        });
                                      }}
                                    />
                                    <span>{tr.maintenance.gcPruneChunks}</span>
                                  </label>
                                </div>

                                <div className="maint-btn-row">
                                  <button
                                    type="button"
                                    className="btn btn-sm chrome"
                                    disabled={
                                      anyMaintBusy ||
                                      isSavingPolicy ||
                                      (!gcPruneWals && !gcPruneChunks)
                                    }
                                    onClick={() => void handleGcRemote(r, true)}
                                  >
                                    {isGcDryRunning
                                      ? tr.quota.dryRunning
                                      : tr.maintenance.gcDryRunBtn}
                                  </button>
                                  <button
                                    type="button"
                                    className="btn btn-sm btn-danger chrome"
                                    disabled={!canConfirmGc || anyMaintBusy || isSavingPolicy}
                                    onClick={() => void handleGcRemote(r, false)}
                                  >
                                    {isGcRunning
                                      ? tr.maintenance.gcRunning
                                      : tr.maintenance.gcConfirmBtn}
                                  </button>
                                  {!canConfirmGc && !gcRes && (
                                    <span style={{ fontSize: 11.5, color: "var(--muted)" }}>
                                      {tr.maintenance.dryRunRequiredHint}
                                    </span>
                                  )}
                                </div>

                                {gcRes && (
                                  <div
                                    className={`notice-box ${
                                      gcRes.dryRun ? "quota-preview-box" : "notice-green"
                                    }`}
                                    style={{ fontSize: 12 }}
                                  >
                                    {gcRes.dryRun ? (
                                      <IconSliders size={13} />
                                    ) : (
                                      <IconCheck size={13} />
                                    )}
                                    <span className="tabular">
                                      {gcRes.dryRun
                                        ? tr.maintenance.gcPreviewResult(
                                            gcRes.walsDeleted,
                                            gcRes.chunksDeleted,
                                            formatQuotaBytes(gcRes.bytesReclaimed),
                                            gcRes.skippedWithinGrace,
                                          )
                                        : tr.maintenance.gcDoneResult(
                                            gcRes.walsDeleted,
                                            gcRes.chunksDeleted,
                                            formatQuotaBytes(gcRes.bytesReclaimed),
                                            gcRes.skippedWithinGrace,
                                          )}
                                    </span>
                                  </div>
                                )}
                              </div>
                            </div>
                          )}
                        </>
                      )}
                    </div>
                  )}
                </div>
              );
            })
          )}
        </div>
      </div>
    </div>
  );
}
