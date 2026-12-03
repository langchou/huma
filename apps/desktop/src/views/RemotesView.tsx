import { useCallback, useEffect, useRef, useState } from "react";
import { QuotaDonutRing } from "../components/EditorialVisuals.tsx";
import {
  IconAlert,
  IconBranch,
  IconCheck,
  IconChevronDown,
  IconChevronRight,
  IconChevronUp,
  IconCloudflare,
  IconFolder,
  IconGoogleDrive,
  IconLocalFolderColor,
  IconLock,
  IconPlus,
  IconRclone,
  IconS3Bucket,
  IconSliders,
  IconSync,
  IconWebDavNas,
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
  formatQuotaBytes,
  getQuotaMeterSummary,
  isGdriveRemote,
  isQuotaSupportedRemote,
  isR2Remote,
  quotaPolicyToDraft,
  type QuotaEditorDraft,
} from "../lib/quota-helpers.ts";
import type {
  ConfiguredRemote,
  Locale,
  RemoteProvider,
  RemoteQuotaExceedAction,
  RemoteQuotaPreset,
  RemoteQuotaReport,
  RemoteRotateResult,
  ToolAvailability,
  UpsertRemoteRequest,
} from "../lib/types.ts";

interface RemotesViewProps {
  remotes: ConfiguredRemote[];
  tools: ToolAvailability | null;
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
  | "webdav"
  | "local-folder"
  | "rclone";

const WIZARD_PROVIDER_CARDS: readonly WizardProviderCardId[] = [
  "cloudflare-r2",
  "gdrive",
  "s3",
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
  remote: Pick<ConfiguredRemote, "kind" | "providerHint" | "url">,
): "gdrive-free" | "r2-free" | false {
  if (isGdriveRemote(remote)) return "gdrive-free";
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
  setAsDefault: boolean;
  enableR2FreeQuota: boolean;
  enableGdriveFreeQuota: boolean;
}

function emptyWizard(): WizardFormState {
  return {
    mode: "add",
    provider: "cf-r2",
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
    setAsDefault: false,
    enableR2FreeQuota: true,
    enableGdriveFreeQuota: true,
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

  // Per-remote storage quota & rotation drawer state
  const [quotas, setQuotas] = useState<Record<string, RemoteQuotaReport>>({});
  const [loadingQuotas, setLoadingQuotas] = useState<Record<string, boolean>>({});
  const [quotaErrors, setQuotaErrors] = useState<Record<string, string | null>>({});
  const [expandedQuotaRemote, setExpandedQuotaRemote] = useState<string | null>(null);
  const [drafts, setDrafts] = useState<Record<string, QuotaEditorDraft>>({});
  const [rotateResults, setRotateResults] = useState<Record<string, RemoteRotateResult>>({});
  const [savingQuotaRemote, setSavingQuotaRemote] = useState<string | null>(null);
  const [rotatingOp, setRotatingOp] = useState<{ name: string; dryRun: boolean } | null>(null);
  const requestedQuotasRef = useRef<Set<string>>(new Set());

  const loadQuota = useCallback(
    async (remoteName: string) => {
      setLoadingQuotas((prev) => ({ ...prev, [remoteName]: true }));
      setQuotaErrors((prev) => ({ ...prev, [remoteName]: null }));
      try {
        const report = await humaApi.getRemoteQuota(remoteName);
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

  // Measure object-store remotes lazily on mount / when new remotes appear
  useEffect(() => {
    const activeNames = new Set(remotes.map((r) => r.name));
    for (const seen of requestedQuotasRef.current) {
      if (!activeNames.has(seen)) {
        requestedQuotasRef.current.delete(seen);
      }
    }
    for (const remote of remotes) {
      if (!isQuotaSupportedRemote(remote)) continue;
      if (requestedQuotasRef.current.has(remote.name)) continue;
      requestedQuotasRef.current.add(remote.name);
      void loadQuota(remote.name);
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
        defaultFreePresetForRemote(remote),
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
          defaultFreePresetForRemote(remote),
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
        defaultFreePresetForRemote(remote),
      );
    const policy = draftToQuotaPolicy(draft);
    setSavingQuotaRemote(remote.name);
    try {
      const saved = await humaApi.setRemoteQuota(remote.name, policy);
      setDrafts((prev) => ({
        ...prev,
        [remote.name]: quotaPolicyToDraft(saved, defaultFreePresetForRemote(remote)),
      }));
      await onRefreshRemotes();
      await loadQuota(remote.name);
      onNotify(tr.quota.savedToast(remote.name), "success");
    } catch (err) {
      onNotify(formatIpcError(err), "error");
    } finally {
      setSavingQuotaRemote(null);
    }
  };

  const handleRotateRemote = async (remote: ConfiguredRemote, dryRun: boolean) => {
    const draft =
      drafts[remote.name] ??
      quotaPolicyToDraft(
        quotas[remote.name]?.policy ?? remote.quota,
        defaultFreePresetForRemote(remote),
      );
    const maxAgeParsed = draft.maxAgeDays.trim() ? Number(draft.maxAgeDays.trim()) : undefined;
    const maxAgeDays =
      maxAgeParsed !== undefined && Number.isFinite(maxAgeParsed) && maxAgeParsed >= 1
        ? Math.min(3650, Math.round(maxAgeParsed))
        : undefined;

    setRotatingOp({ name: remote.name, dryRun });
    try {
      const result = await humaApi.rotateRemote({
        remoteName: remote.name,
        dryRun,
        compactBundles: draft.compactBundles,
        pruneOrphanBlobs: draft.pruneOrphanBlobs,
        evictOldestBlobs: draft.evictOldestBlobs,
        maxAgeDays,
        keepBundles: draft.keepRecentBundles,
        targetPercent: draft.targetPercent,
      });
      setRotateResults((prev) => ({ ...prev, [remote.name]: result }));
      if (!dryRun && result.quotaAfter) {
        setQuotas((prev) => ({ ...prev, [remote.name]: result.quotaAfter }));
        onQuotaUpdated?.(remote.name, result.quotaAfter);
        onNotify(
          tr.quota.rotatedToast(remote.name, formatQuotaBytes(result.freedBytes)),
          "success",
        );
      }
    } catch (err) {
      onNotify(formatIpcError(err), "error");
    } finally {
      setRotatingOp(null);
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
          applyFreeTierCap: form.enableGdriveFreeQuota,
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

        const req: UpsertRemoteRequest = {
          name: remoteName,
          mode: form.mode,
          provider: form.provider,
          url: buildRemoteUrl(form),
          setAsDefault: form.setAsDefault,
          endpoint: computedEndpoint,
          region:
            form.provider === "s3" || form.provider === "r2"
              ? form.region.trim() || undefined
              : undefined,
          accountId: form.provider === "r2" ? form.accountId.trim() || undefined : undefined,
          accessKeyId:
            form.provider === "r2" || form.provider === "s3"
              ? form.accessKeyId.trim() || undefined
              : undefined,
          secretAccessKey:
            form.provider === "r2" || form.provider === "s3"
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
            form.provider === "webdav" && form.webdavAuthMode === "bearer"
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
            form.provider !== "git-remote" && !form.clearEncryption
              ? form.passphrase.trim() || undefined
              : undefined,
          clearEncryption: form.clearEncryption || undefined,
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
        form.provider === "webdav" ||
        form.provider === "rclone"
      ) {
        requestedQuotasRef.current.add(remoteName);
        void loadQuota(remoteName);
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

              {/* Visual Provider Card Grid (Symmetrical 3x2 Official Brand Bento) */}
              <div style={{ display: "flex", flexDirection: "column", gap: 7 }}>
                <span className="field-label">{tr.remotes.providerLabel}</span>
                <div className="provider-card-grid" role="radiogroup" aria-label={tr.remotes.providerLabel}>
                  {WIZARD_PROVIDER_CARDS.map((cardId) => {
                    const active =
                      cardId === "cloudflare-r2"
                        ? form.provider === "cf-r2" || form.provider === "r2"
                        : form.provider === cardId;
                    const freeBadge =
                      cardId === "gdrive"
                        ? { label: tr.remotes.providerBadgeGdriveFree, green: true }
                        : cardId === "cloudflare-r2"
                          ? { label: tr.remotes.providerBadgeR2Free, green: false }
                          : null;
                    const cardLabel =
                      cardId === "cloudflare-r2"
                        ? tr.remotes.providerCardR2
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
                                  : "cf-r2"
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
                                  : prev.region || "us-east-1",
                            };
                          });
                        }}
                      >
                        <div className="provider-card-top">
                          <span className="provider-card-icon">{renderProviderIcon(cardId)}</span>
                          {freeBadge && (
                            <span className={`pill ${freeBadge.green ? "pill-green" : ""}`}>
                              {freeBadge.label}
                            </span>
                          )}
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
                        {tools && !tools.wrangler ? (
                          <div className="span-2 notice-box notice-amber">
                            <IconAlert size={14} />
                            <span>{tr.remotes.oauthMissingWrangler}</span>
                          </div>
                        ) : (
                          <div className="span-2 gdrive-status-hint">
                            <IconCloudflare size={15} />
                            <span>{tr.remotes.oauthHint}</span>
                          </div>
                        )}
                      </>
                    ) : (
                      <>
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

                {form.provider === "s3" && (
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
                        placeholder="https://s3.us-east-1.amazonaws.com"
                      />
                    </label>
                    <label className="field">
                      <span className="field-label">{tr.remotes.region}</span>
                      <input
                        className="input mono"
                        value={form.region}
                        onChange={(e) => setForm((p) => ({ ...p, region: e.target.value }))}
                        placeholder="us-east-1"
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
                    <label className="field span-2">
                      <span className="field-label">{tr.remotes.sessionToken}</span>
                      <input
                        type="password"
                        className="input mono"
                        value={form.sessionToken}
                        onChange={(e) => setForm((p) => ({ ...p, sessionToken: e.target.value }))}
                      />
                    </label>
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
                    disabled={saving || (form.provider === "cf-r2" && tools?.wrangler === false)}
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
              const gdriveRemote = isGdriveRemote(r);
              const report = quotas[r.name] ?? null;
              const isLoadingQuota = Boolean(loadingQuotas[r.name]);
              const quotaErr = quotaErrors[r.name] ?? null;
              const isExpanded = expandedQuotaRemote === r.name;
              const meter = report && report.supported ? getQuotaMeterSummary(report) : null;
              const draft =
                drafts[r.name] ??
                quotaPolicyToDraft(report?.policy ?? r.quota, defaultFreePresetForRemote(r));
              const rotateRes = rotateResults[r.name] ?? null;
              const isSavingPolicy = savingQuotaRemote === r.name;
              const isDryRunning = rotatingOp?.name === r.name && rotatingOp.dryRun;
              const isRotatingNow = rotatingOp?.name === r.name && !rotatingOp.dryRun;
              const anyRotateBusy = rotatingOp?.name === r.name;

              const isGdriveFreeTier = report?.freeTier?.provider === "google-drive";
              const freeTierBadgeLabel = isGdriveFreeTier
                ? tr.quota.gdriveFreeBadge
                : tr.quota.r2FreeBadge;
              const freeTierContextLabel = report?.freeTier
                ? isGdriveFreeTier
                  ? tr.quota.gdriveFreeContext(report.freeTier.usagePercent)
                  : tr.quota.r2FreeContext(report.freeTier.usagePercent)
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
              const exceedOptions: Array<[RemoteQuotaExceedAction, string]> = [
                ["rotate", tr.quota.onExceedRotate],
                ["block", tr.quota.onExceedBlock],
                ["warn", tr.quota.onExceedWarn],
              ];

              return (
                <div key={r.name} className="remote-entry">
                  <div
                    className="remote-entry-head"
                    style={{ flexWrap: "wrap" }}
                  >
                    <div style={{ minWidth: 0, flex: 1, display: "flex", flexDirection: "column", gap: 4 }}>
                      <div style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: 6 }}>
                        <span style={{ fontSize: 13.5, fontWeight: 600 }}>{r.name}</span>
                        <span className="tag-chip">
                          {renderProviderIcon(gdriveRemote ? "gdrive" : r.providerHint, 13)}
                          <span>{tr.remotes.providers[r.providerHint] ?? r.kind}</span>
                        </span>
                        {r.isDefault && (
                          <span className="pill pill-accent">{tr.remotes.defaultBadge}</span>
                        )}
                        {r.hasEncryptionPassphrase ? (
                          <span className="pill pill-green">
                            <IconLock size={11} />
                            <span>{tr.remotes.e2eeBadge}</span>
                          </span>
                        ) : r.providerHint === "git-remote" ? (
                          <span className="pill">{tr.remotes.plainGitBadge}</span>
                        ) : null}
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

                    <div style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: 6, flexShrink: 0 }}>
                      {quotaSupported && (
                        <button
                          type="button"
                          className={`btn btn-sm chrome ${isExpanded ? "btn-active-soft" : ""}`}
                          onClick={() => toggleQuotaDrawer(r)}
                          aria-expanded={isExpanded}
                        >
                          <IconSliders size={11} />
                          <span>{tr.quota.toggleBtn}</span>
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
                        onClick={() => onSyncRemote(r.name)}
                        disabled={busyRemote === r.name}
                      >
                        {tr.remotes.syncThis}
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

                  {/* Live Storage Usage & R2 Free-Tier Capacity Meter */}
                  {quotaSupported && (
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
                              {report.freeTier && (
                                <span
                                  className="pill tabular"
                                  title={freeTierContextLabel ?? undefined}
                                >
                                  {isGdriveFreeTier && <IconGoogleDrive size={11} />}
                                  <span>{freeTierBadgeLabel}</span>
                                </span>
                              )}
                              {report.overCap ? (
                                <span className="pill pill-red">{tr.quota.overCapBadge}</span>
                              ) : report.overWarning ? (
                                <span className="pill pill-amber">{tr.quota.warnBadge}</span>
                              ) : !meter.hasCap && !report.freeTier ? (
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
                          onClick={() => void loadQuota(r.name)}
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
                            <span>
                              {tr.quota.bundlesLabel}:{" "}
                              <strong className="mono">{formatQuotaBytes(report.bundlesBytes)}</strong>{" "}
                              <span style={{ color: "var(--muted)" }}>({report.bundleCount})</span>
                            </span>
                            <span className="quota-sep" aria-hidden="true">·</span>
                            <span>
                              {tr.quota.blobsLabel}:{" "}
                              <strong className="mono">{formatQuotaBytes(report.blobsBytes)}</strong>{" "}
                              <span style={{ color: "var(--muted)" }}>({report.blobCount})</span>
                            </span>
                            <span className="quota-sep" aria-hidden="true">·</span>
                            <span>
                              {tr.quota.reclaimableLabel}:{" "}
                              <strong
                                className="mono"
                                style={{
                                  color:
                                    report.reclaimableBytes > 0 ? "var(--accent)" : "var(--fg-2)",
                                }}
                              >
                                {formatQuotaBytes(report.reclaimableBytes)}
                              </strong>
                            </span>
                            {report.freeTier && freeTierContextLabel && (
                              <>
                                <span className="quota-sep" aria-hidden="true">·</span>
                                <span style={{ color: "var(--muted)" }}>
                                  {freeTierContextLabel}
                                </span>
                              </>
                            )}
                          </div>
                          {report.unfetchedRefs && report.unfetchedRefs.length > 0 && (
                            <div style={{ fontSize: 11.5, color: "var(--muted)", marginTop: 4 }}>
                              {tr.quota.unfetchedRefsNote(report.unfetchedRefs.length)}
                            </div>
                          )}
                        </>
                      )}
                    </div>
                  )}

                  {/* Expandable Quota & Rotate Policy Drawer */}
                  {quotaSupported && isExpanded && (
                    <div className="quota-drawer">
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
                                  onChange={(e) => updateDraft(r, { customGb: e.target.value })}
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
                                  updateDraft(r, { warnPercent: Number(e.target.value) || 80 })
                                }
                              />
                            </label>
                          </div>
                        )}
                      </div>

                      <div className="quota-drawer-section">
                        <div className="quota-drawer-row">
                          <span className="field-label">{tr.quota.onExceedLabel}</span>
                          <div className="segmented chrome">
                            {exceedOptions.map(([actionId, actionLabel]) => (
                              <button
                                key={actionId}
                                type="button"
                                className={`seg-btn ${draft.onExceed === actionId ? "active" : ""}`}
                                onClick={() => updateDraft(r, { onExceed: actionId })}
                              >
                                {actionLabel}
                              </button>
                            ))}
                          </div>
                        </div>
                      </div>

                      <div className="quota-drawer-section">
                        <span className="field-label">{tr.quota.rotateSectionLabel}</span>
                        <div className="quota-options-col">
                          <div className="quota-check-inline">
                            <label className="checkbox-row">
                              <input
                                type="checkbox"
                                checked={draft.compactBundles}
                                onChange={(e) =>
                                  updateDraft(r, { compactBundles: e.target.checked })
                                }
                              />
                              <span>{tr.quota.compactBundles}</span>
                            </label>
                            <div className="quota-mini-param">
                              <span style={{ fontSize: 11.5, color: "var(--muted)" }}>
                                {tr.quota.keepRecentLabel}
                              </span>
                              <input
                                type="number"
                                className="input input-sm mono tabular"
                                style={{ width: 64 }}
                                min={1}
                                max={50}
                                disabled={!draft.compactBundles}
                                value={draft.keepRecentBundles}
                                onChange={(e) =>
                                  updateDraft(r, {
                                    keepRecentBundles: Number(e.target.value) || 2,
                                  })
                                }
                              />
                              {tr.quota.keepRecentUnit && (
                                <span style={{ fontSize: 11.5, color: "var(--muted)" }}>
                                  {tr.quota.keepRecentUnit}
                                </span>
                              )}
                            </div>
                          </div>

                          <label className="checkbox-row">
                            <input
                              type="checkbox"
                              checked={draft.pruneOrphanBlobs}
                              onChange={(e) =>
                                updateDraft(r, { pruneOrphanBlobs: e.target.checked })
                              }
                            />
                            <span>{tr.quota.pruneOrphanBlobs}</span>
                          </label>

                          <div>
                            <label className="checkbox-row">
                              <input
                                type="checkbox"
                                checked={draft.evictOldestBlobs}
                                onChange={(e) =>
                                  updateDraft(r, { evictOldestBlobs: e.target.checked })
                                }
                              />
                              <span>{tr.quota.evictOldestBlobs}</span>
                            </label>
                            <div style={{ fontSize: 11.5, color: "var(--muted)", paddingLeft: 23, marginTop: 2 }}>
                              {tr.quota.evictOldestHint}
                            </div>
                          </div>

                          <div className="quota-inline-inputs" style={{ paddingTop: 2 }}>
                            <label className="field" style={{ maxWidth: 180 }}>
                              <span className="field-label">{tr.quota.maxAgeDaysLabel}</span>
                              <input
                                type="number"
                                className="input input-sm mono tabular"
                                min={1}
                                max={3650}
                                placeholder={tr.quota.maxAgeDaysPlaceholder}
                                value={draft.maxAgeDays}
                                onChange={(e) => updateDraft(r, { maxAgeDays: e.target.value })}
                              />
                            </label>
                            <label className="field" style={{ maxWidth: 160 }}>
                              <span className="field-label">{tr.quota.targetPercentLabel}</span>
                              <input
                                type="number"
                                className="input input-sm mono tabular"
                                min={20}
                                max={95}
                                value={draft.targetPercent}
                                onChange={(e) =>
                                  updateDraft(r, { targetPercent: Number(e.target.value) || 80 })
                                }
                              />
                            </label>
                          </div>
                        </div>
                      </div>

                      {/* Inline Dry-Run Preview / Post-Rotate Summary */}
                      {rotateRes && (
                        <div
                          className={`notice-box ${rotateRes.dryRun ? "quota-preview-box" : "notice-green"}`}
                        >
                          <span style={{ flexShrink: 0, marginTop: 1 }}>
                            {rotateRes.dryRun ? <IconSliders size={13} /> : <IconCheck size={13} />}
                          </span>
                          <div style={{ display: "flex", flexDirection: "column", gap: 3, minWidth: 0 }}>
                            <div style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: 8 }}>
                              <span style={{ fontWeight: 560 }}>
                                {rotateRes.dryRun ? tr.quota.previewTitle : tr.quota.rotatedTitle}
                              </span>
                              <span className="mono tabular" style={{ fontSize: 11.5 }}>
                                {tr.quota.previewSummary(
                                  formatQuotaBytes(rotateRes.beforeBytes),
                                  formatQuotaBytes(rotateRes.afterBytes),
                                  formatQuotaBytes(rotateRes.freedBytes),
                                )}
                              </span>
                            </div>
                            {rotateRes.freedBytes === 0 ? (
                              <div style={{ color: "var(--muted)" }}>{tr.quota.previewZero}</div>
                            ) : (
                              <div className="tabular" style={{ display: "flex", flexWrap: "wrap", gap: "2px 12px", color: "var(--fg-2)" }}>
                                {rotateRes.bundlesRemoved > 0 && (
                                  <span>
                                    {tr.quota.previewBundles(
                                      rotateRes.bundlesRemoved,
                                      formatQuotaBytes(rotateRes.bundlesFreedBytes),
                                    )}
                                  </span>
                                )}
                                {rotateRes.orphanBlobsRemoved > 0 && (
                                  <span>
                                    {tr.quota.previewOrphans(
                                      rotateRes.orphanBlobsRemoved,
                                      formatQuotaBytes(rotateRes.orphanBlobsFreedBytes),
                                    )}
                                  </span>
                                )}
                                {rotateRes.evictedBlobsRemoved > 0 && (
                                  <span>
                                    {tr.quota.previewEvicted(
                                      rotateRes.evictedBlobsRemoved,
                                      formatQuotaBytes(rotateRes.evictedBlobsFreedBytes),
                                    )}
                                  </span>
                                )}
                              </div>
                            )}
                            {rotateRes.skippedUnfetchedRefs.length > 0 && (
                              <div style={{ fontSize: 11.5, color: "var(--muted)" }}>
                                {tr.quota.skippedRefsNote(rotateRes.skippedUnfetchedRefs.length)}
                              </div>
                            )}
                          </div>
                        </div>
                      )}

                      <div className="quota-drawer-footer">
                        <div style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: 8 }}>
                          <button
                            type="button"
                            className="btn btn-sm chrome"
                            disabled={anyRotateBusy || isSavingPolicy}
                            onClick={() => void handleRotateRemote(r, true)}
                          >
                            {isDryRunning ? tr.quota.dryRunning : tr.quota.dryRunBtn}
                          </button>
                          <button
                            type="button"
                            className="btn btn-sm chrome"
                            disabled={anyRotateBusy || isSavingPolicy}
                            onClick={() => void handleRotateRemote(r, false)}
                          >
                            {isRotatingNow ? tr.quota.rotating : tr.quota.rotateNowBtn}
                          </button>
                        </div>
                        <button
                          type="button"
                          className="btn btn-sm btn-primary chrome"
                          disabled={isSavingPolicy || anyRotateBusy}
                          onClick={() => void handleSaveQuotaPolicy(r)}
                        >
                          {isSavingPolicy ? tr.quota.savingPolicy : tr.quota.savePolicyBtn}
                        </button>
                      </div>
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
