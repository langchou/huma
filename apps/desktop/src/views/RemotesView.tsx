import { useState } from "react";
import { IconAlert, IconFolder, IconLock, IconPlus } from "../components/Icons.tsx";
import { formatRelativeTime, type TranslationBundle } from "../lib/i18n.ts";
import { formatIpcError, humaApi } from "../lib/ipc.ts";
import type {
  ConfiguredRemote,
  Locale,
  RemoteProvider,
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
  onNotify: (msg: string, tone?: "info" | "success" | "error") => void;
}

const PROVIDER_ORDER: RemoteProvider[] = [
  "r2",
  "cf-r2",
  "s3",
  "webdav",
  "git-remote",
  "local-folder",
  "rclone",
];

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
  gitUrl: string;
  localPath: string;
  rcloneRemote: string;
  rclonePath: string;
  passphrase: string;
  clearEncryption: boolean;
  setAsDefault: boolean;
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
    username: "",
    password: "",
    bearerToken: "",
    gitUrl: "git@github.com:user/huma-sessions.git",
    localPath: "",
    rcloneRemote: "",
    rclonePath: "",
    passphrase: "",
    clearEncryption: false,
    setAsDefault: false,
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

  if (remote.providerHint === "r2") {
    const parsed = parseBucketAndPrefix(remote.url, "r2://");
    base.bucket = parsed.bucket;
    base.prefix = parsed.prefix;
  } else if (remote.providerHint === "cf-r2") {
    const parsed = parseBucketAndPrefix(remote.url, "cf-r2://");
    base.bucket = parsed.bucket;
    base.prefix = parsed.prefix;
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
  onNotify,
}: RemotesViewProps) {
  const [wizardOpen, setWizardOpen] = useState(false);
  const [form, setForm] = useState<WizardFormState>(() => emptyWizard());
  const [saving, setSaving] = useState(false);
  const [testingName, setTestingName] = useState<string | null>(null);
  const [busyRemote, setBusyRemote] = useState<string | null>(null);

  const openAddWizard = () => {
    const next = emptyWizard();
    next.name = remotes.length === 0 ? "origin" : "";
    next.setAsDefault = remotes.length === 0;
    setForm(next);
    setWizardOpen(true);
  };

  const openEditWizard = (remote: ConfiguredRemote) => {
    setForm(wizardFromRemote(remote));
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
    const remoteName = form.name.trim() || `remote-${remotes.length + 1}`;
    setSaving(true);
    try {
      if (form.provider === "cf-r2" && form.mode === "add") {
        await humaApi.mountCloudflareOauth({
          bucket: form.bucket.trim() || "huma-storage",
          prefix: form.prefix.trim() || undefined,
          remoteName,
          passphrase: form.passphrase.trim() || undefined,
          pullAfter: false,
        });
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
          encryptionPassphrase:
            form.provider !== "git-remote" && !form.clearEncryption
              ? form.passphrase.trim() || undefined
              : undefined,
          clearEncryption: form.clearEncryption || undefined,
          initLocalBareRepo: form.provider === "local-folder" ? true : undefined,
        };
        await humaApi.upsertRemote(req);
      }

      await onRefreshRemotes();
      setWizardOpen(false);
      onNotify(tr.toasts.remoteSaved(remoteName), "success");
    } catch (err) {
      onNotify(formatIpcError(err), "error");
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

              {/* 7 Provider Preset Pills */}
              <div style={{ display: "flex", flexDirection: "column", gap: 6 }}>
                <span className="field-label">{tr.remotes.providerLabel}</span>
                <div style={{ display: "flex", flexWrap: "wrap", gap: 6 }}>
                  {PROVIDER_ORDER.map((pid) => (
                    <button
                      key={pid}
                      type="button"
                      className={`agent-pill chrome ${form.provider === pid ? "active" : ""}`}
                      onClick={() =>
                        setForm((prev) => ({
                          ...prev,
                          provider: pid,
                          region: pid === "r2" ? "auto" : prev.region || "us-east-1",
                        }))
                      }
                    >
                      {tr.remotes.providers[pid]}
                    </button>
                  ))}
                </div>
              </div>

              {/* Dynamic Form Fields per Provider */}
              <div className="form-grid">
                <label className="field">
                  <span className="field-label">{tr.remotes.remoteName}</span>
                  <input
                    className="input mono"
                    value={form.name}
                    disabled={form.mode === "edit"}
                    onChange={(e) => setForm((p) => ({ ...p, name: e.target.value }))}
                    placeholder="origin"
                    required
                  />
                </label>

                {(form.provider === "r2" || form.provider === "cf-r2" || form.provider === "s3") && (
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
                  </>
                )}

                {form.provider === "r2" && (
                  <>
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
                  </>
                )}

                {form.provider === "s3" && (
                  <>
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

                {form.provider === "git-remote" && (
                  <>
                    <label className="field span-2">
                      <span className="field-label">{tr.remotes.gitUrl}</span>
                      <input
                        className="input mono"
                        value={form.gitUrl}
                        onChange={(e) => setForm((p) => ({ ...p, gitUrl: e.target.value }))}
                        placeholder="git@github.com:org/huma-sessions.git"
                        required
                      />
                    </label>
                    <div
                      className="span-2"
                      style={{ fontSize: 11.5, color: "var(--muted)" }}
                    >
                      {tr.remotes.gitE2eeNote}
                    </div>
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

                {form.provider === "cf-r2" && (
                  <div className="span-2">
                    {tools && !tools.wrangler ? (
                      <div className="notice-box notice-amber">
                        <IconAlert size={14} />
                        <span>{tr.remotes.oauthMissingWrangler}</span>
                      </div>
                    ) : (
                      <div
                        style={{
                          padding: "9px 12px",
                          borderRadius: 8,
                          background: "var(--bg)",
                          border: "1px solid var(--line)",
                          fontSize: 12,
                          color: "var(--muted)",
                        }}
                      >
                        {tr.remotes.oauthHint}
                      </div>
                    )}
                  </div>
                )}

                {form.provider !== "git-remote" && (
                  <label className="field span-2">
                    <span className="field-label">
                      <IconLock size={11} />
                      <span>{tr.remotes.e2eeLabel}</span>
                    </span>
                    <input
                      type="password"
                      className="input"
                      value={form.passphrase}
                      disabled={form.clearEncryption}
                      onChange={(e) => setForm((p) => ({ ...p, passphrase: e.target.value }))}
                      placeholder={tr.remotes.e2eePlaceholder}
                    />
                    {form.mode === "edit" && (
                      <label className="checkbox-row" style={{ marginTop: 4, fontSize: 12, color: "var(--muted)" }}>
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
              </div>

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
                    {saving
                      ? tr.remotes.wizardUpdating
                      : form.provider === "cf-r2" && form.mode === "add"
                        ? tr.remotes.oauthAction
                        : tr.remotes.wizardSave}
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
            remotes.map((r) => (
              <div
                key={r.name}
                className="list-row"
                style={{ flexWrap: "wrap", padding: "12px 15px" }}
              >
                <div style={{ minWidth: 0, flex: 1, display: "flex", flexDirection: "column", gap: 4 }}>
                  <div style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: 6 }}>
                    <span style={{ fontSize: 13.5, fontWeight: 600 }}>{r.name}</span>
                    <span className="tag-chip">
                      {tr.remotes.providers[r.providerHint] ?? r.kind}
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
                  <button
                    type="button"
                    className="btn btn-sm chrome"
                    onClick={() => openEditWizard(r)}
                    disabled={busyRemote === r.name}
                  >
                    {tr.remotes.edit}
                  </button>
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
            ))
          )}
        </div>
      </div>
    </div>
  );
}
