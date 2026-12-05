//! Pure-Rust Huma v2 Remote Storage, Mode A & Mode B Enterprise Sync, Quota, Explicit Compact/GC, and Native OAuth.
//!
//! Zero external `huma` CLI, `git`, or `wrangler` subprocess calls!

use crate::config::{
    clear_remote_credentials as clear_creds_file, has_remote_credentials, has_remote_encryption,
    load_config, load_credentials, now_iso_string, read_json_object, save_credentials,
    update_config, write_json_atomic, CredentialsFile, StoredRemoteCredential,
};
use crate::engine::{default_device_id, map_core_err, V2Engine};
use crate::error::{strip_ansi_escapes, IpcError, IpcResult};
use crate::paths::{
    expand_tilde, find_binary_in_path, resolve_default_gdrive_client_id,
    resolve_default_gdrive_client_secret, validate_cli_value, validate_remote_name, HumaPaths,
};
use crate::types::{
    ClearRemoteCredentialsResponse, CompactRemoteResult, ConfigPatch, ConfiguredRemote,
    GcRemoteResult, ListRemotesResponse, MountCloudflareOauthResponse, MountGoogleDriveOauthInput,
    MountGoogleDriveOauthResponse, ProviderStorageQuota as DesktopProviderStorageQuota,
    RemoteFreeTierInfo, RemoteQuotaPolicy, RemoteQuotaReport, RemoteRotatePolicy,
    RemoteRotateResult, RemoveRemoteResponse, SetDefaultRemoteResponse, UpsertRemoteInput,
    VerifyRemoteResponse, CLOUDFLARE_R2_FREE_STORAGE_BYTES, CLOUDFLARE_R2_SAFE_CAP_BYTES,
    GOOGLE_DRIVE_FREE_STORAGE_BYTES, GOOGLE_DRIVE_SAFE_CAP_BYTES,
};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use huma_core::crypto::providers::PassphraseKeyProvider;
use huma_core::db::{SyncCursorRecord, V2Database};
use huma_core::ids::{sanitize_device_id, ContentHash, OrgId, GLOBAL_PROJECT_ID};
use huma_core::model::{EncTier, HwalEventPayload, KeyScope};
use huma_core::traits::KeyProvider;
use huma_core::wal::outbox_record_to_hwal_event;
use huma_storage::mode_a::{
    BidirectionalSyncReport, HydrationMode, ModeACatalog, ModeASyncEngine, PullProgress,
    PullProgressCallback, PullReport, PushOptions, PushProgress, PushProgressCallback, PushReport,
    VaultEncryptionConfig,
};
use huma_storage::mode_b::{
    resolve_mode_b_passphrase_cipher, CipherMode, ModeBConfig, ModeBServerCatalog,
    ModeBSyncEngine, PresignOp,
};
use huma_storage::quota::{
    evaluate_quota, is_gdrive_paid_or_unlimited, resolve_gdrive_quota_policy,
    summarize_remote_storage, QuotaExceedAction as StorageQuotaExceedAction,
    RemoteQuotaPolicy as StorageQuotaPolicy, RemoteQuotaPreset as StorageQuotaPreset,
    CLOUDFLARE_R2_FREE_CLASS_A_OPS, CLOUDFLARE_R2_FREE_CLASS_B_OPS,
};
use huma_storage::stores::create_object_store;
use huma_storage::url::{
    GDriveCredentials, HumaServerCredentials, RemoteConfig, RemoteCredentials, S3Credentials,
    WebDavCredentials,
};
use huma_storage::{CompactOptions, GcOptions, ObjectStore, StorageError, SyncCatalog};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use url::Url;

pub const GOOGLE_DRIVE_OAUTH_TIMEOUT_SECS: u64 = 240;
pub const QUOTA_CACHE_TTL_SECS: i64 = 10 * 60; // 10 minutes

pub type UpsertRemoteParams = UpsertRemoteInput;

// ---------------------------------------------------------------------------
// Per-Remote Single-Flight Sync Guard & Persistent Quota Cache
// ---------------------------------------------------------------------------

static ACTIVE_REMOTE_SYNCS: OnceLock<StdMutex<HashSet<String>>> = OnceLock::new();
static QUOTA_CACHE_LOCK: OnceLock<StdMutex<()>> = OnceLock::new();
static NEXT_GDRIVE_OAUTH_ATTEMPT_ID: AtomicU64 = AtomicU64::new(1);
static ACTIVE_GDRIVE_OAUTH: OnceLock<StdMutex<Option<ActiveGdriveOauthSlot>>> = OnceLock::new();

fn gdrive_oauth_cancelled_error() -> IpcError {
    IpcError::new(
        "GDRIVE_OAUTH_CANCELLED",
        "Google Drive authorization was cancelled.",
    )
}

#[derive(Clone)]
struct GdriveOauthCancelToken {
    rx: tokio::sync::watch::Receiver<bool>,
}

impl GdriveOauthCancelToken {
    fn new() -> (tokio::sync::watch::Sender<bool>, Self) {
        let (tx, rx) = tokio::sync::watch::channel(false);
        (tx, Self { rx })
    }

    fn is_cancelled(&self) -> bool {
        *self.rx.borrow()
    }

    fn check_cancelled(&self) -> IpcResult<()> {
        if self.is_cancelled() {
            Err(gdrive_oauth_cancelled_error())
        } else {
            Ok(())
        }
    }

    async fn cancelled(&mut self) {
        if *self.rx.borrow() {
            return;
        }
        let _ = self.rx.wait_for(|cancelled| *cancelled).await;
    }
}

async fn run_cancellable<F, T>(
    cancel: &mut Option<&mut GdriveOauthCancelToken>,
    fut: F,
) -> IpcResult<T>
where
    F: std::future::Future<Output = T>,
{
    if let Some(tok) = cancel.as_deref() {
        tok.check_cancelled()?;
    }
    match cancel.as_deref_mut() {
        Some(tok) => {
            tokio::select! {
                biased;
                _ = tok.cancelled() => Err(gdrive_oauth_cancelled_error()),
                res = fut => Ok(res),
            }
        }
        None => Ok(fut.await),
    }
}

struct ActiveGdriveOauthSlot {
    attempt_id: u64,
    cancel_tx: tokio::sync::watch::Sender<bool>,
    done_rx: tokio::sync::watch::Receiver<bool>,
}

fn active_gdrive_oauth() -> &'static StdMutex<Option<ActiveGdriveOauthSlot>> {
    ACTIVE_GDRIVE_OAUTH.get_or_init(|| StdMutex::new(None))
}

struct GdriveOauthAttemptGuard {
    attempt_id: u64,
    done_tx: tokio::sync::watch::Sender<bool>,
    cancel_token: GdriveOauthCancelToken,
}

impl GdriveOauthAttemptGuard {
    /// Claims exclusive ownership of the interactive Google Drive OAuth flow, canceling and
    /// waiting for any prior in-flight attempt (and its `rclone` child holding port 53682)
    /// to terminate cleanly first.
    async fn begin() -> Self {
        let attempt_id = NEXT_GDRIVE_OAUTH_ATTEMPT_ID.fetch_add(1, AtomicOrdering::Relaxed);
        let (cancel_tx, cancel_token) = GdriveOauthCancelToken::new();
        let (done_tx, done_rx) = tokio::sync::watch::channel(false);

        let prev = {
            let mut slot = active_gdrive_oauth()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            slot.replace(ActiveGdriveOauthSlot {
                attempt_id,
                cancel_tx,
                done_rx,
            })
        };

        // Construct guard before awaiting `prev_slot` so dropping this future mid-wait still
        // signals `done_tx` and removes our slot from `ACTIVE_GDRIVE_OAUTH`.
        let guard = Self {
            attempt_id,
            done_tx,
            cancel_token,
        };

        if let Some(mut prev_slot) = prev {
            let _ = prev_slot.cancel_tx.send(true);
            let _ = tokio::time::timeout(
                Duration::from_secs(3),
                prev_slot.done_rx.wait_for(|done| *done),
            )
            .await;
        }

        guard
    }

    fn check_cancelled(&self) -> IpcResult<()> {
        self.cancel_token.check_cancelled()
    }

    fn cancel_token_mut(&mut self) -> &mut GdriveOauthCancelToken {
        &mut self.cancel_token
    }
}

impl Drop for GdriveOauthAttemptGuard {
    fn drop(&mut self) {
        let _ = self.done_tx.send(true);
        let mut slot = active_gdrive_oauth()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if slot.as_ref().is_some_and(|s| s.attempt_id == self.attempt_id) {
            *slot = None;
        }
    }
}

/// Cancels any currently running interactive Google Drive OAuth attempt (killing any active
/// `rclone` child process and releasing port `53682` or loopback callback listener).
pub async fn cancel_google_drive_oauth() -> bool {
    let prev = {
        let mut slot = active_gdrive_oauth()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        slot.take()
    };
    if let Some(mut prev_slot) = prev {
        let _ = prev_slot.cancel_tx.send(true);
        let _ = tokio::time::timeout(
            Duration::from_secs(3),
            prev_slot.done_rx.wait_for(|done| *done),
        )
        .await;
        true
    } else {
        false
    }
}

fn active_remote_syncs() -> &'static StdMutex<HashSet<String>> {
    ACTIVE_REMOTE_SYNCS.get_or_init(|| StdMutex::new(HashSet::new()))
}

fn quota_cache_lock() -> &'static StdMutex<()> {
    QUOTA_CACHE_LOCK.get_or_init(|| StdMutex::new(()))
}

/// Builds a canonical per-Huma-home, per-remote lock key so production callers share one lock
/// per remote while parallel unit tests with isolated temp homes never collide.
pub fn remote_sync_lock_key(paths: &HumaPaths, remote_name: &str) -> String {
    format!("{}::{remote_name}", paths.home.to_string_lossy())
}

/// RAII single-flight guard ensuring at most one active sync targets a given remote at a time.
/// Panics, errors, and cancelled futures automatically drop this guard and release the lock.
#[derive(Debug)]
pub struct RemoteSyncGuard {
    remote_key: String,
}

impl RemoteSyncGuard {
    /// Attempts to claim exclusive sync ownership for `remote_key`.
    /// Returns `None` immediately if a sync is already active for `remote_key`.
    pub fn try_acquire(remote_key: impl Into<String>) -> Option<Self> {
        let key = remote_key.into();
        let mut set = active_remote_syncs()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if set.insert(key.clone()) {
            Some(Self { remote_key: key })
        } else {
            None
        }
    }

    pub fn remote_key(&self) -> &str {
        &self.remote_key
    }
}

impl Drop for RemoteSyncGuard {
    fn drop(&mut self) {
        let mut set = active_remote_syncs()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        set.remove(&self.remote_key);
    }
}

/// Returns `true` when `remote_name` currently has an active sync in flight for `paths`.
pub fn is_remote_sync_in_flight(paths: &HumaPaths, remote_name: &str) -> bool {
    let key = remote_sync_lock_key(paths, remote_name);
    let set = active_remote_syncs()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    set.contains(&key)
}

/// Outcome of a single-flight guarded bidirectional sync call.
#[derive(Debug, Clone)]
pub enum BidirectionalSyncOutcome {
    Completed {
        remote_name: String,
        report: BidirectionalSyncReport,
    },
    AlreadyInProgress {
        remote_name: String,
    },
}

impl BidirectionalSyncOutcome {
    pub fn already_in_progress(&self) -> bool {
        matches!(self, Self::AlreadyInProgress { .. })
    }

    pub fn remote_name(&self) -> &str {
        match self {
            Self::Completed { remote_name, .. } | Self::AlreadyInProgress { remote_name } => {
                remote_name
            }
        }
    }

    pub fn to_json(&self, local_snapshot: Option<Value>) -> Value {
        match self {
            Self::Completed {
                remote_name,
                report,
            } => {
                let mut val = bidirectional_report_to_json(remote_name, report);
                if let Some(obj) = val.as_object_mut() {
                    obj.insert(
                        "localSnapshot".to_string(),
                        local_snapshot.unwrap_or(Value::Null),
                    );
                }
                val
            }
            Self::AlreadyInProgress { remote_name } => already_in_progress_sync_json(remote_name),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CachedQuotaEntry {
    url: String,
    cached_at: String,
    report: RemoteQuotaReport,
}

fn read_quota_cache_map(paths: &HumaPaths) -> HashMap<String, CachedQuotaEntry> {
    if !paths.v2_quota_cache_path.is_file() {
        return HashMap::new();
    }
    fs::read_to_string(&paths.v2_quota_cache_path)
        .ok()
        .and_then(|raw| serde_json::from_str::<HashMap<String, CachedQuotaEntry>>(&raw).ok())
        .unwrap_or_default()
}

fn write_quota_cache_map(paths: &HumaPaths, map: &HashMap<String, CachedQuotaEntry>) {
    if let Ok(val) = serde_json::to_value(map) {
        let _ = write_json_atomic(&paths.v2_quota_cache_path, &val, 0o644);
    }
}

fn load_valid_cached_quota(
    paths: &HumaPaths,
    remote_name: &str,
    expected_url: &str,
    now: DateTime<Utc>,
) -> Option<RemoteQuotaReport> {
    let _guard = quota_cache_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let map = read_quota_cache_map(paths);
    let entry = map.get(remote_name)?;
    if entry.url != expected_url {
        return None;
    }
    let cached_dt = DateTime::parse_from_rfc3339(&entry.cached_at)
        .ok()?
        .with_timezone(&Utc);
    let age = now.signed_duration_since(cached_dt);
    if age < ChronoDuration::seconds(-60) || age >= ChronoDuration::seconds(QUOTA_CACHE_TTL_SECS) {
        return None;
    }
    let mut report = entry.report.clone();
    report.cached_at = Some(entry.cached_at.clone());
    report.from_cache = Some(true);
    Some(report)
}

fn store_cached_quota(
    paths: &HumaPaths,
    remote_name: &str,
    url: &str,
    cached_at: &str,
    report: &RemoteQuotaReport,
) {
    let _guard = quota_cache_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut map = read_quota_cache_map(paths);
    let mut stored = report.clone();
    stored.cached_at = Some(cached_at.to_string());
    stored.from_cache = Some(false);
    map.insert(
        remote_name.to_string(),
        CachedQuotaEntry {
            url: url.to_string(),
            cached_at: cached_at.to_string(),
            report: stored,
        },
    );
    write_quota_cache_map(paths, &map);
}

/// Invalidates the persisted quota cache entry for `remote_name` in `~/.huma/v2/quota-cache.json`.
pub fn invalidate_quota_cache(paths: &HumaPaths, remote_name: &str) {
    let _guard = quota_cache_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if !paths.v2_quota_cache_path.is_file() {
        return;
    }
    let mut map = read_quota_cache_map(paths);
    if map.remove(remote_name).is_some() {
        write_quota_cache_map(paths, &map);
    }
}

fn is_rclone_gdrive_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.len() < "rclone://".len()
        || !trimmed[.."rclone://".len()].eq_ignore_ascii_case("rclone://")
    {
        return false;
    }
    let rest = &trimmed["rclone://".len()..];
    let remote_name = rest.split(['/', ':']).next().unwrap_or("").trim();
    remote_name.eq_ignore_ascii_case("huma-gdrive")
}

pub fn infer_provider_hint(kind: &str, url: &str, account_id: Option<&str>) -> String {
    match kind {
        "cf-r2" => "cf-r2".to_string(),
        "gdrive" => "gdrive".to_string(),
        "oss" => "oss".to_string(),
        "huma-server" => "huma-server".to_string(),
        "s3" => {
            if url.starts_with("r2://") || account_id.is_some_and(|s| !s.trim().is_empty()) {
                "r2".to_string()
            } else if url.starts_with("oss://") {
                "oss".to_string()
            } else {
                "s3".to_string()
            }
        }
        "webdav" => "webdav".to_string(),
        "rclone" => {
            if is_rclone_gdrive_url(url) {
                "gdrive".to_string()
            } else {
                "rclone".to_string()
            }
        }
        "local" => "local-folder".to_string(),
        "git" => {
            if url.starts_with("file://")
                || url.starts_with('/')
                || url.starts_with("~/")
                || url.starts_with("./")
                || url.starts_with("../")
                || (url.len() >= 3
                    && url.as_bytes()[0].is_ascii_alphabetic()
                    && url.as_bytes()[1] == b':')
            {
                "local-folder".to_string()
            } else {
                "git-remote".to_string()
            }
        }
        other => other.to_string(),
    }
}

fn build_configured_remote(
    name: &str,
    entry: &Value,
    default_remote: Option<&str>,
    creds: &CredentialsFile,
) -> Option<ConfiguredRemote> {
    let url = entry.get("url").and_then(Value::as_str)?.to_string();
    let kind = entry.get("kind").and_then(Value::as_str)?.to_string();
    let endpoint = entry
        .get("endpoint")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let region = entry
        .get("region")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let account_id = entry
        .get("accountId")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let updated_at = entry
        .get("updatedAt")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let quota = entry
        .get("quota")
        .and_then(|v| serde_json::from_value::<RemoteQuotaPolicy>(v.clone()).ok());
    let hydration_mode = entry
        .get("hydrationMode")
        .and_then(Value::as_str)
        .map(ToString::to_string)
        .or_else(|| Some("on-demand".to_string()));
    let has_enc = has_remote_encryption(creds, name);
    let enc_tier = entry
        .get("encTier")
        .and_then(Value::as_str)
        .map(ToString::to_string)
        .or_else(|| {
            Some(if has_enc {
                "e2ee-passphrase".to_string()
            } else {
                "none".to_string()
            })
        });

    let mut provider_hint = infer_provider_hint(&kind, &url, account_id.as_deref());
    if kind == "rclone"
        && quota.as_ref().and_then(|q| q.preset.as_deref()) == Some("gdrive-free")
    {
        provider_hint = "gdrive".to_string();
    }

    Some(ConfiguredRemote {
        name: name.to_string(),
        url,
        kind,
        provider_hint,
        endpoint,
        region,
        account_id,
        has_stored_credentials: has_remote_credentials(creds, name),
        has_encryption_passphrase: has_enc,
        is_default: default_remote == Some(name),
        updated_at,
        quota,
        hydration_mode,
        enc_tier,
    })
}

/// Lists configured remotes WITHOUT ever exposing secret credentials or encryption passphrases.
pub fn list_remotes_sync(paths: &HumaPaths) -> IpcResult<ListRemotesResponse> {
    let config = load_config(paths)?;
    let creds = load_credentials(paths).unwrap_or_default();
    let default_remote = config
        .get("defaultRemote")
        .and_then(Value::as_str)
        .map(ToString::to_string);

    let mut remotes = Vec::new();
    if let Some(map) = config.get("remotes").and_then(Value::as_object) {
        for (name, entry) in map {
            if let Some(item) =
                build_configured_remote(name, entry, default_remote.as_deref(), &creds)
            {
                remotes.push(item);
            }
        }
    }
    remotes.sort_by(|a, b| a.name.cmp(&b.name));

    Ok(ListRemotesResponse {
        default_remote,
        remotes,
    })
}

const GIT_REMOTE_UNSUPPORTED_MSG: &str =
    "Git repositories are not supported as cloud upload remotes. Use Cloudflare R2, Google Drive, S3, OSS, WebDAV, Huma Server, rclone, or a local synced folder instead.";

fn looks_like_remote_git_url(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    lower.starts_with("https://")
        || lower.starts_with("http://")
        || lower.starts_with("ssh://")
        || lower.starts_with("git://")
        || lower.starts_with("git@")
}

/// Normalizes and sanitizes the remote URL for the chosen provider preset, stripping any inline credentials.
pub fn normalize_remote_url_for_provider(provider: &str, raw_url: &str) -> IpcResult<String> {
    if raw_url.contains('\0') || raw_url.contains('\n') || raw_url.contains('\r') {
        return Err(IpcError::invalid_input(
            "Remote URL cannot be empty or contain control characters.",
        ));
    }
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Err(IpcError::invalid_input(
            "Remote URL cannot be empty or contain control characters.",
        ));
    }

    match provider {
        "webdav" => {
            let converted = if let Some(rest) = trimmed.strip_prefix("https://") {
                format!("webdavs://{rest}")
            } else if let Some(rest) = trimmed.strip_prefix("http://") {
                format!("webdav://{rest}")
            } else if trimmed.starts_with("webdavs://") || trimmed.starts_with("webdav://") {
                trimmed.to_string()
            } else {
                format!("webdavs://{trimmed}")
            };

            let is_tls = converted.starts_with("webdavs://");
            let http_equiv = if is_tls {
                format!("https://{}", &converted["webdavs://".len()..])
            } else {
                format!("http://{}", &converted["webdav://".len()..])
            };
            let mut parsed = Url::parse(&http_equiv)
                .map_err(|_| IpcError::invalid_input(format!("Invalid WebDAV URL: \"{raw_url}\"")))?;
            let _ = parsed.set_username("");
            let _ = parsed.set_password(None);
            let host = parsed
                .host_str()
                .ok_or_else(|| IpcError::invalid_input("WebDAV URL is missing hostname."))?;
            let port_part = parsed.port().map(|p| format!(":{p}")).unwrap_or_default();
            let path = parsed.path().trim_end_matches('/');
            let scheme = if is_tls { "webdavs" } else { "webdav" };
            Ok(format!("{scheme}://{host}{port_part}{path}"))
        }
        "huma-server" => {
            let http_equiv = if let Some(rest) = trimmed.strip_prefix("huma-server://") {
                let candidate_http = format!("http://{rest}");
                let is_loopback = Url::parse(&candidate_http)
                    .ok()
                    .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
                    .is_some_and(|h| {
                        h == "127.0.0.1" || h == "localhost" || h == "::1" || h == "[::1]"
                    });
                if is_loopback {
                    candidate_http
                } else {
                    format!("https://{rest}")
                }
            } else if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
                trimmed.to_string()
            } else {
                format!("https://{trimmed}")
            };
            let mut parsed = Url::parse(&http_equiv).map_err(|_| {
                IpcError::invalid_input(format!("Invalid Huma Server URL: \"{raw_url}\""))
            })?;
            let _ = parsed.set_username("");
            let _ = parsed.set_password(None);
            let host = parsed
                .host_str()
                .ok_or_else(|| IpcError::invalid_input("Huma Server URL is missing hostname."))?;
            let port_part = parsed.port().map(|p| format!(":{p}")).unwrap_or_default();
            let path = parsed.path().trim_end_matches('/');
            let scheme = parsed.scheme();
            Ok(format!("{scheme}://{host}{port_part}{path}"))
        }
        "r2" => {
            if trimmed.starts_with("r2://") {
                Ok(trimmed.to_string())
            } else {
                Ok(format!("r2://{}", trimmed.trim_start_matches('/')))
            }
        }
        "cf-r2" => {
            if trimmed.starts_with("cf-r2://") {
                Ok(trimmed.to_string())
            } else {
                Ok(format!("cf-r2://{}", trimmed.trim_start_matches('/')))
            }
        }
        "oss" => {
            if trimmed.starts_with("oss://") {
                Ok(trimmed.to_string())
            } else {
                Ok(format!("oss://{}", trimmed.trim_start_matches('/')))
            }
        }
        "gdrive" => normalize_gdrive_url(raw_url),
        "s3" => {
            if trimmed.starts_with("s3://") {
                Ok(trimmed.to_string())
            } else {
                Ok(format!("s3://{}", trimmed.trim_start_matches('/')))
            }
        }
        "rclone" => {
            if trimmed.starts_with("rclone://") {
                Ok(trimmed.to_string())
            } else {
                Ok(format!("rclone://{}", trimmed.trim_start_matches('/')))
            }
        }
        "local" | "local-folder" => {
            if looks_like_remote_git_url(trimmed) {
                return Err(IpcError::invalid_input(GIT_REMOTE_UNSUPPORTED_MSG));
            }
            let stripped = trimmed
                .strip_prefix("file://")
                .or_else(|| trimmed.strip_prefix("local://"))
                .unwrap_or(trimmed);
            if stripped.starts_with('-') {
                return Err(IpcError::invalid_input(
                    "Local folder path cannot start with '-'.",
                ));
            }
            let expanded = expand_tilde(stripped);
            Ok(expanded.to_string_lossy().into_owned())
        }
        "git-remote" | "git" => Err(IpcError::invalid_input(GIT_REMOTE_UNSUPPORTED_MSG)),
        other => {
            if looks_like_remote_git_url(trimmed) {
                return Err(IpcError::invalid_input(GIT_REMOTE_UNSUPPORTED_MSG));
            }
            Err(IpcError::invalid_input(format!(
                "Unsupported remote provider preset: \"{other}\""
            )))
        }
    }
}

fn normalize_gdrive_url(raw: &str) -> IpcResult<String> {
    if raw.chars().any(char::is_control) {
        return Err(IpcError::invalid_input(
            "Google Drive URL cannot contain control characters.",
        ));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(IpcError::invalid_input(
            "Google Drive URL must specify a folder name, appDataFolder, or folder/<id>.",
        ));
    }

    let (had_scheme, rest) = if trimmed.len() >= "gdrive://".len()
        && trimmed[.."gdrive://".len()].eq_ignore_ascii_case("gdrive://")
    {
        (true, &trimmed["gdrive://".len()..])
    } else if trimmed.contains("://") {
        return Err(IpcError::invalid_input(format!(
            "Invalid Google Drive URL scheme: \"{trimmed}\". Expected gdrive:// or a folder name."
        )));
    } else {
        (false, trimmed)
    };

    if !had_scheme && rest.starts_with('-') {
        return Err(IpcError::invalid_input(
            "Google Drive folder name cannot start with '-'.",
        ));
    }

    if rest.contains('\\') {
        return Err(IpcError::invalid_input(
            "Google Drive path cannot contain backslashes.",
        ));
    }

    let cleaned = rest.trim().trim_matches('/');
    if cleaned.is_empty() {
        return Err(IpcError::invalid_input(
            "Google Drive URL must specify a folder name, appDataFolder, or folder/<id>.",
        ));
    }

    let mut segments: Vec<&str> = Vec::new();
    for seg in cleaned.split('/') {
        let seg_trimmed = seg.trim();
        if seg_trimmed.is_empty() || seg_trimmed == "." || seg_trimmed == ".." {
            return Err(IpcError::invalid_input(format!(
                "Invalid Google Drive path segment in \"{trimmed}\"."
            )));
        }
        segments.push(seg_trimmed);
    }

    if segments[0] == "folder" {
        if segments.len() < 2 {
            return Err(IpcError::invalid_input(
                "Google Drive folder ID URL must be in the form gdrive://folder/<id>.",
            ));
        }
        let folder_id = segments[1];
        if folder_id.is_empty()
            || folder_id.starts_with('-')
            || !folder_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        {
            return Err(IpcError::invalid_input(format!(
                "Invalid Google Drive folder ID \"{folder_id}\"."
            )));
        }
    }

    Ok(format!("gdrive://{}", segments.join("/")))
}

fn provider_to_remote_kind(provider: &str) -> IpcResult<&'static str> {
    match provider {
        "cf-r2" => Ok("cf-r2"),
        "gdrive" => Ok("gdrive"),
        "oss" => Ok("oss"),
        "r2" | "s3" => Ok("s3"),
        "webdav" => Ok("webdav"),
        "rclone" => Ok("rclone"),
        "huma-server" => Ok("huma-server"),
        "local" | "local-folder" => Ok("local"),
        "git-remote" | "git" => Err(IpcError::invalid_input(GIT_REMOTE_UNSUPPORTED_MSG)),
        other => Err(IpcError::invalid_input(format!(
            "Unsupported remote provider preset: \"{other}\""
        ))),
    }
}

fn normalize_hydration_mode(raw: Option<&str>) -> IpcResult<Option<&'static str>> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some("on-demand") | Some("lazy") => Ok(Some("on-demand")),
        Some("eager") => Ok(Some("eager")),
        Some(other) => Err(IpcError::invalid_input(format!(
            "Invalid hydrationMode \"{other}\". Expected \"on-demand\" or \"eager\"."
        ))),
    }
}

fn normalize_enc_tier(raw: Option<&str>) -> IpcResult<Option<&'static str>> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some("none") => Ok(Some("none")),
        Some("e2ee-passphrase") | Some("e2ee_passphrase") | Some("e2ee") => {
            Ok(Some("e2ee-passphrase"))
        }
        Some("e2ee-x25519") | Some("e2ee_x25519") => Ok(Some("e2ee-x25519")),
        Some("enterprise-kms") | Some("enterprise_kms") | Some("kms") => {
            Ok(Some("enterprise-kms"))
        }
        Some(other) => Err(IpcError::invalid_input(format!(
            "Invalid encTier \"{other}\". Expected \"none\", \"e2ee-passphrase\", \"e2ee-x25519\", or \"enterprise-kms\"."
        ))),
    }
}

fn validate_secret_value(raw: &str, label: &str) -> IpcResult<String> {
    if raw.contains('\0')
        || raw.contains('\r')
        || raw.contains('\n')
        || raw.chars().any(char::is_control)
    {
        return Err(IpcError::invalid_input(format!(
            "{label} cannot contain control characters."
        )));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(IpcError::invalid_input(format!("{label} cannot be empty.")));
    }
    Ok(trimmed.to_string())
}

fn trim_opt(opt: Option<String>) -> Option<String> {
    opt.and_then(|s| {
        let t = s.trim().to_string();
        if t.is_empty() {
            None
        } else {
            Some(t)
        }
    })
}

fn trim_and_validate_secret_opt(opt: Option<String>, label: &str) -> IpcResult<Option<String>> {
    match opt {
        Some(raw) => {
            if raw.contains('\0')
                || raw.contains('\r')
                || raw.contains('\n')
                || raw.chars().any(char::is_control)
            {
                return Err(IpcError::invalid_input(format!(
                    "{label} cannot contain control characters."
                )));
            }
            if raw.trim().is_empty() {
                Ok(None)
            } else {
                Ok(Some(validate_secret_value(&raw, label)?))
            }
        }
        None => Ok(None),
    }
}

/// Atomically adds or updates a remote in `config.json` and stores any transport secrets or
/// encryption passphrases strictly in `0600 credentials.json` (zero `git` or `huma` CLI calls!).
pub fn upsert_remote_sync(
    paths: &HumaPaths,
    params: UpsertRemoteInput,
) -> IpcResult<ConfiguredRemote> {
    if !paths.config_path.is_file() {
        return Err(IpcError::not_initialized(&paths.home.to_string_lossy()));
    }

    let name = validate_remote_name(&params.name)?;
    let mode = params.mode.trim().to_ascii_lowercase();
    if mode != "add" && mode != "edit" {
        return Err(IpcError::invalid_input(format!(
            "Invalid upsert mode \"{}\": expected \"add\" or \"edit\".",
            params.mode
        )));
    }

    let provider = params.provider.trim().to_ascii_lowercase();
    let kind = provider_to_remote_kind(&provider)?;
    let sanitized_url = normalize_remote_url_for_provider(&provider, &params.url)?;
    let validated_quota = match params.quota {
        Some(ref policy) => Some(validate_and_normalize_quota_policy(policy)?),
        None => None,
    };
    let hydration_mode = normalize_hydration_mode(params.hydration_mode.as_deref())?;
    let enc_tier = normalize_enc_tier(params.enc_tier.as_deref())?;

    let endpoint = match trim_opt(params.endpoint) {
        Some(ep) => Some(validate_cli_value(&ep, "endpoint")?),
        None => None,
    };
    let region = match trim_opt(params.region) {
        Some(reg) => Some(validate_cli_value(&reg, "region")?),
        None => None,
    };
    let account_id = match trim_opt(params.account_id) {
        Some(aid) => Some(validate_cli_value(&aid, "accountId")?),
        None => None,
    };

    let access_key_id = trim_and_validate_secret_opt(params.access_key_id, "accessKeyId")?;
    let secret_access_key =
        trim_and_validate_secret_opt(params.secret_access_key, "secretAccessKey")?;
    let session_token = trim_and_validate_secret_opt(params.session_token, "sessionToken")?;
    let username = trim_and_validate_secret_opt(params.username, "username")?;
    let password = trim_and_validate_secret_opt(params.password, "password")?;
    let bearer_token = trim_and_validate_secret_opt(params.bearer_token, "bearerToken")?;
    let client_id = trim_and_validate_secret_opt(params.client_id, "clientId")?;
    let client_secret = trim_and_validate_secret_opt(params.client_secret, "clientSecret")?;
    let refresh_token = trim_and_validate_secret_opt(params.refresh_token, "refreshToken")?;
    let access_token = trim_and_validate_secret_opt(params.access_token, "accessToken")?;
    let account_email = trim_and_validate_secret_opt(params.account_email, "accountEmail")?;
    let root_folder_id = trim_and_validate_secret_opt(params.root_folder_id, "rootFolderId")?;
    let encryption_passphrase =
        trim_and_validate_secret_opt(params.encryption_passphrase, "encryptionPassphrase")?;

    // For local remotes: ensure directory exists (zero `git init --bare`!)
    if kind == "local" {
        let dir_for_init = PathBuf::from(&sanitized_url);
        if !dir_for_init.exists() {
            fs::create_dir_all(&dir_for_init).map_err(|e| {
                IpcError::io(
                    format!(
                        "Failed to create local remote directory {}",
                        dir_for_init.display()
                    ),
                    e,
                )
            })?;
        }
    }

    let mut root = read_json_object(&paths.config_path)?;
    let prev_entry = root
        .get("remotes")
        .and_then(Value::as_object)
        .and_then(|m| m.get(&name))
        .cloned();

    if mode == "add" && prev_entry.is_some() {
        return Err(IpcError::invalid_input(format!(
            "Remote \"{name}\" already exists. Edit the existing remote instead."
        )));
    }

    let prev_kind = prev_entry
        .as_ref()
        .and_then(|e| e.get("kind"))
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let prev_quota = prev_entry.as_ref().and_then(|e| e.get("quota")).cloned();
    let prev_hydration = prev_entry
        .as_ref()
        .and_then(|e| e.get("hydrationMode"))
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let prev_enc_tier = prev_entry
        .as_ref()
        .and_then(|e| e.get("encTier"))
        .and_then(Value::as_str)
        .map(ToString::to_string);

    let now = now_iso_string();
    let mut entry_obj = Map::new();
    entry_obj.insert("url".to_string(), Value::String(sanitized_url));
    entry_obj.insert("kind".to_string(), Value::String(kind.to_string()));
    if matches!(kind, "s3" | "cf-r2" | "oss") {
        if let Some(ref ep) = endpoint {
            entry_obj.insert("endpoint".to_string(), Value::String(ep.clone()));
        }
        if let Some(ref reg) = region {
            entry_obj.insert("region".to_string(), Value::String(reg.clone()));
        }
        if let Some(ref aid) = account_id {
            entry_obj.insert("accountId".to_string(), Value::String(aid.clone()));
        }
    } else if kind == "huma-server" {
        if let Some(ref aid) = account_id {
            entry_obj.insert("accountId".to_string(), Value::String(aid.clone()));
        } else if mode == "edit" {
            if let Some(prev_aid) = prev_entry.as_ref().and_then(|e| e.get("accountId")).cloned() {
                entry_obj.insert("accountId".to_string(), prev_aid);
            }
        }
        if let Some(prev_org) = prev_entry.as_ref().and_then(|e| e.get("orgId")).cloned() {
            entry_obj.insert("orgId".to_string(), prev_org);
        }
    }
    if let Some(ref quota_policy) = validated_quota {
        entry_obj.insert("quota".to_string(), serde_json::to_value(quota_policy)?);
    } else if mode == "edit" {
        if let Some(existing_quota) = prev_quota {
            entry_obj.insert("quota".to_string(), existing_quota);
        }
    }
    if let Some(hm) = hydration_mode {
        entry_obj.insert("hydrationMode".to_string(), Value::String(hm.to_string()));
    } else if let Some(prev_hm) = prev_hydration {
        entry_obj.insert("hydrationMode".to_string(), Value::String(prev_hm));
    }
    if let Some(tier) = enc_tier {
        entry_obj.insert("encTier".to_string(), Value::String(tier.to_string()));
    } else if params.clear_encryption == Some(true) {
        entry_obj.insert("encTier".to_string(), Value::String("none".to_string()));
    } else if encryption_passphrase.is_some() {
        entry_obj.insert(
            "encTier".to_string(),
            Value::String("e2ee-passphrase".to_string()),
        );
    } else if let Some(prev_tier) = prev_enc_tier {
        entry_obj.insert("encTier".to_string(), Value::String(prev_tier));
    }
    entry_obj.insert("updatedAt".to_string(), Value::String(now.clone()));

    let mut remotes_map = root
        .get("remotes")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    remotes_map.insert(name.clone(), Value::Object(entry_obj));
    root.insert("remotes".to_string(), Value::Object(remotes_map));

    let current_default_is_unset = root
        .get("defaultRemote")
        .and_then(Value::as_str)
        .map(str::trim)
        .is_none_or(str::is_empty);
    if params.set_as_default == Some(true) || (mode == "add" && current_default_is_unset) {
        root.insert("defaultRemote".to_string(), Value::String(name.clone()));
    }
    root.insert("updatedAt".to_string(), Value::String(now));
    write_json_atomic(&paths.config_path, &Value::Object(root), 0o644)?;

    // Atomically merge & persist transport credentials + E2EE passphrase in 0600 credentials.json
    let mut creds = load_credentials(paths).unwrap_or_default();
    let mut creds_dirty = false;

    let kind_changed = prev_kind.as_deref().is_some_and(|pk| pk != kind);
    let previous_remote_cred = if kind_changed {
        if creds.remotes.remove(&name).is_some() {
            creds_dirty = true;
        }
        if creds.encryption.remove(&name).is_some() {
            creds_dirty = true;
        }
        None
    } else {
        creds.remotes.get(&name).cloned()
    };

    if matches!(kind, "s3" | "cf-r2" | "oss") {
        let (prev_ak, prev_sk, prev_st, prev_enc) = match &previous_remote_cred {
            Some(StoredRemoteCredential::S3 {
                access_key_id,
                secret_access_key,
                session_token,
                encryption_passphrase,
                ..
            }) => (
                Some(access_key_id.clone()),
                Some(secret_access_key.clone()),
                session_token.clone(),
                encryption_passphrase.clone(),
            ),
            _ => (None, None, None, None),
        };
        let final_ak = access_key_id.or(prev_ak);
        let final_sk = secret_access_key.or(prev_sk);
        let final_st = session_token.or(prev_st);

        if let (Some(ak), Some(sk)) = (final_ak, final_sk) {
            creds.remotes.insert(
                name.clone(),
                StoredRemoteCredential::S3 {
                    access_key_id: ak,
                    secret_access_key: sk,
                    session_token: final_st,
                    endpoint: endpoint.clone(),
                    region: region.clone(),
                    account_id: account_id.clone(),
                    encryption_passphrase: prev_enc,
                },
            );
            creds_dirty = true;
        }
    } else if kind == "webdav" {
        let (prev_u, prev_p, prev_t, prev_enc) = match &previous_remote_cred {
            Some(StoredRemoteCredential::Webdav {
                username,
                password,
                bearer_token,
                encryption_passphrase,
            }) => (
                username.clone(),
                password.clone(),
                bearer_token.clone(),
                encryption_passphrase.clone(),
            ),
            _ => (None, None, None, None),
        };
        let has_new_auth = username.is_some() || password.is_some() || bearer_token.is_some();
        if has_new_auth {
            creds.remotes.insert(
                name.clone(),
                StoredRemoteCredential::Webdav {
                    username: username.or(prev_u),
                    password: password.or(prev_p),
                    bearer_token: bearer_token.or(prev_t),
                    encryption_passphrase: prev_enc,
                },
            );
            creds_dirty = true;
        }
    } else if kind == "huma-server" {
        let (prev_tok, prev_enc) = match &previous_remote_cred {
            Some(StoredRemoteCredential::HumaServer {
                bearer_token,
                encryption_passphrase,
            }) => (Some(bearer_token.clone()), encryption_passphrase.clone()),
            _ => (None, None),
        };
        if let Some(tok) = bearer_token.or(prev_tok) {
            creds.remotes.insert(
                name.clone(),
                StoredRemoteCredential::HumaServer {
                    bearer_token: tok,
                    encryption_passphrase: prev_enc,
                },
            );
            creds_dirty = true;
        }
    } else if kind == "gdrive" {
        let has_new_gdrive = client_id.is_some()
            || client_secret.is_some()
            || refresh_token.is_some()
            || access_token.is_some()
            || account_email.is_some()
            || root_folder_id.is_some();
        if has_new_gdrive {
            let (
                prev_cid,
                prev_csec,
                prev_rt,
                prev_at,
                prev_at_exp,
                prev_email,
                prev_root_id,
                prev_enc,
            ) = match &previous_remote_cred {
                Some(StoredRemoteCredential::Gdrive {
                    client_id,
                    client_secret,
                    refresh_token,
                    access_token,
                    access_token_expires_at,
                    account_email,
                    root_folder_id,
                    encryption_passphrase,
                }) => (
                    client_id.clone(),
                    client_secret.clone(),
                    refresh_token.clone(),
                    access_token.clone(),
                    access_token_expires_at.clone(),
                    account_email.clone(),
                    root_folder_id.clone(),
                    encryption_passphrase.clone(),
                ),
                _ => (None, None, None, None, None, None, None, None),
            };
            let client_id_changed = match (&client_id, &prev_cid) {
                (Some(new_cid), Some(old_cid)) => new_cid != old_cid,
                _ => false,
            };
            let refresh_token_provided = refresh_token.is_some();
            let token_replaced =
                access_token.is_some() || refresh_token_provided || client_id_changed;
            let next_client_secret = if client_id_changed {
                client_secret
            } else {
                client_secret.or(prev_csec)
            };
            let next_refresh_token = if client_id_changed {
                refresh_token
            } else {
                refresh_token.or(prev_rt)
            };
            let next_access_token = if access_token.is_some() {
                access_token
            } else if refresh_token_provided || client_id_changed {
                None
            } else {
                prev_at
            };
            creds.remotes.insert(
                name.clone(),
                StoredRemoteCredential::Gdrive {
                    client_id: client_id.or(prev_cid),
                    client_secret: next_client_secret,
                    refresh_token: next_refresh_token,
                    access_token: next_access_token,
                    access_token_expires_at: if token_replaced { None } else { prev_at_exp },
                    account_email: account_email.or(prev_email),
                    root_folder_id: root_folder_id.or(prev_root_id),
                    encryption_passphrase: prev_enc,
                },
            );
            creds_dirty = true;
        }
    }

    if params.clear_encryption == Some(true) {
        if creds.encryption.remove(&name).is_some() {
            creds_dirty = true;
        }
        if let Some(cred) = creds.remotes.get_mut(&name) {
            match cred {
                StoredRemoteCredential::Webdav {
                    encryption_passphrase,
                    ..
                }
                | StoredRemoteCredential::S3 {
                    encryption_passphrase,
                    ..
                }
                | StoredRemoteCredential::Gdrive {
                    encryption_passphrase,
                    ..
                }
                | StoredRemoteCredential::HumaServer {
                    encryption_passphrase,
                    ..
                } => {
                    if encryption_passphrase.take().is_some() {
                        creds_dirty = true;
                    }
                }
            }
        }
    } else if let Some(pass) = encryption_passphrase {
        creds.encryption.insert(name.clone(), pass);
        creds_dirty = true;
    }

    if creds_dirty {
        save_credentials(paths, &creds)?;
    }

    invalidate_quota_cache(paths, &name);

    let listed = list_remotes_sync(paths)?;
    listed
        .remotes
        .into_iter()
        .find(|r| r.name == name)
        .ok_or_else(|| IpcError::internal(format!("Remote \"{name}\" was not found after upsert")))
}

pub async fn upsert_remote(
    paths: &HumaPaths,
    params: UpsertRemoteParams,
) -> IpcResult<ConfiguredRemote> {
    if !paths.config_path.is_file() {
        return Err(IpcError::not_initialized(&paths.home.to_string_lossy()));
    }
    let paths_owned = paths.clone();
    tokio::task::spawn_blocking(move || upsert_remote_sync(&paths_owned, params))
        .await
        .map_err(|e| IpcError::internal(format!("upsert_remote task failed: {e}")))?
}

/// Pure-Rust atomic remote removal from `config.json` and `credentials.json` (zero CLI!).
pub fn remove_remote_sync(paths: &HumaPaths, name: &str) -> IpcResult<RemoveRemoteResponse> {
    if !paths.config_path.is_file() {
        return Err(IpcError::not_initialized(&paths.home.to_string_lossy()));
    }
    let valid_name = validate_remote_name(name)?;
    let mut root = read_json_object(&paths.config_path)?;
    let mut remotes_map = root
        .get("remotes")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();

    if remotes_map.remove(&valid_name).is_none() {
        return Err(IpcError::not_found(format!(
            "Remote \"{valid_name}\" is not configured."
        )));
    }

    let mut next_default = root
        .get("defaultRemote")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    if next_default.as_deref() == Some(valid_name.as_str()) {
        let mut remaining: Vec<String> = remotes_map.keys().cloned().collect();
        remaining.sort();
        next_default = remaining.into_iter().next();
        match &next_default {
            Some(next) => {
                root.insert("defaultRemote".to_string(), Value::String(next.clone()));
            }
            None => {
                root.insert("defaultRemote".to_string(), Value::Null);
            }
        }
    }

    root.insert("remotes".to_string(), Value::Object(remotes_map));
    root.insert("updatedAt".to_string(), Value::String(now_iso_string()));
    write_json_atomic(&paths.config_path, &Value::Object(root), 0o644)?;
    let _ = clear_creds_file(paths, &valid_name);
    invalidate_quota_cache(paths, &valid_name);

    Ok(RemoveRemoteResponse {
        removed: valid_name,
        next_default,
    })
}

pub async fn remove_remote(paths: &HumaPaths, name: String) -> IpcResult<RemoveRemoteResponse> {
    let paths_owned = paths.clone();
    tokio::task::spawn_blocking(move || remove_remote_sync(&paths_owned, &name))
        .await
        .map_err(|e| IpcError::internal(format!("remove_remote task failed: {e}")))?
}

pub fn set_default_remote_sync(
    paths: &HumaPaths,
    name: &str,
) -> IpcResult<SetDefaultRemoteResponse> {
    let valid_name = validate_remote_name(name)?;
    let config = load_config(paths)?;
    let exists = config
        .get("remotes")
        .and_then(Value::as_object)
        .is_some_and(|m| m.contains_key(&valid_name));
    if !exists {
        return Err(IpcError::not_found(format!(
            "Remote \"{valid_name}\" is not configured."
        )));
    }
    let patch = ConfigPatch {
        default_remote: Some(Some(valid_name.clone())),
        ..Default::default()
    };
    let _ = update_config(paths, &patch)?;
    Ok(SetDefaultRemoteResponse {
        default_remote: valid_name,
    })
}

pub fn clear_remote_credentials_sync(
    paths: &HumaPaths,
    name: &str,
) -> IpcResult<ClearRemoteCredentialsResponse> {
    let valid_name = validate_remote_name(name)?;
    let (removed_credentials, removed_passphrase) = clear_creds_file(paths, &valid_name)?;
    Ok(ClearRemoteCredentialsResponse {
        remote: valid_name,
        removed_credentials,
        removed_passphrase,
    })
}

// ---------------------------------------------------------------------------
// Pure-Rust huma-storage Resolution & Mode A / Mode B Engine Builders
// ---------------------------------------------------------------------------

struct ResolvedRemoteSpec {
    name: String,
    kind: String,
    url: String,
    org_id: Option<String>,
    config: RemoteConfig,
    credentials: RemoteCredentials,
    hydration_mode: HydrationMode,
    encryption_passphrase: Option<String>,
    enc_tier: Option<String>,
    quota_policy: Option<RemoteQuotaPolicy>,
}

/// Safe, secret-free identity fingerprint for a Mode B SSE subscription target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModeBSseFingerprint {
    pub remote_name: String,
    pub server_url: String,
    pub bearer_token_hash: String,
    pub org_id: Option<String>,
}

/// Resolves and validates the target remote name from an explicit argument or `config.defaultRemote`.
pub fn resolve_target_remote_name(
    paths: &HumaPaths,
    remote_name: Option<&str>,
) -> IpcResult<String> {
    let spec = resolve_remote_spec(paths, remote_name)?;
    Ok(spec.name)
}

fn resolve_remote_spec(
    paths: &HumaPaths,
    remote_name: Option<&str>,
) -> IpcResult<ResolvedRemoteSpec> {
    let cfg = load_config(paths)?;
    let creds = load_credentials(paths).unwrap_or_default();

    let resolved_name = match remote_name.map(str::trim).filter(|s| !s.is_empty()) {
        Some(n) => validate_remote_name(n)?,
        None => cfg
            .get("defaultRemote")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .ok_or_else(|| {
                IpcError::not_found(
                    "No default remote is configured. Add an upload destination in Remotes first.",
                )
            })?,
    };

    let entry = cfg
        .get("remotes")
        .and_then(Value::as_object)
        .and_then(|m| m.get(&resolved_name))
        .ok_or_else(|| {
            IpcError::not_found(format!("Remote \"{resolved_name}\" is not configured."))
        })?;

    let url = entry
        .get("url")
        .and_then(Value::as_str)
        .ok_or_else(|| IpcError::invalid_input(format!("Remote \"{resolved_name}\" has no URL")))?
        .to_string();
    let kind = entry
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("local")
        .to_string();
    let endpoint = entry
        .get("endpoint")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let region = entry
        .get("region")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let account_id = entry
        .get("accountId")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let org_id = entry
        .get("orgId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| {
            account_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
        });
    let quota_policy = entry
        .get("quota")
        .and_then(|v| serde_json::from_value::<RemoteQuotaPolicy>(v.clone()).ok());
    let hydration_mode = match entry.get("hydrationMode").and_then(Value::as_str) {
        Some("eager") => HydrationMode::Eager,
        _ => HydrationMode::OnDemand,
    };
    let enc_tier = entry
        .get("encTier")
        .and_then(Value::as_str)
        .map(ToString::to_string);

    let rclone_bin = find_binary_in_path("rclone", None).map(|p| p.to_string_lossy().into_owned());
    let storage_cfg = RemoteConfig {
        name: resolved_name.clone(),
        url: url.clone(),
        endpoint: endpoint.clone(),
        region: region.clone(),
        account_id: account_id.clone(),
        path_style: None,
        rclone_bin,
    };

    let mut passphrase = creds
        .encryption
        .get(&resolved_name)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let storage_creds = match creds.remotes.get(&resolved_name) {
        Some(StoredRemoteCredential::S3 {
            access_key_id,
            secret_access_key,
            session_token,
            endpoint: cred_ep,
            region: cred_reg,
            account_id: cred_aid,
            encryption_passphrase,
        }) => {
            if passphrase.is_none() {
                passphrase = encryption_passphrase.clone();
            }
            RemoteCredentials::S3(S3Credentials {
                access_key_id: access_key_id.clone(),
                secret_access_key: secret_access_key.clone(),
                session_token: session_token.clone(),
                endpoint: cred_ep.clone().or(endpoint),
                region: cred_reg.clone().or(region),
                account_id: cred_aid.clone().or(account_id),
            })
        }
        Some(StoredRemoteCredential::Webdav {
            username,
            password,
            bearer_token,
            encryption_passphrase,
        }) => {
            if passphrase.is_none() {
                passphrase = encryption_passphrase.clone();
            }
            RemoteCredentials::WebDav(WebDavCredentials {
                username: username.clone(),
                password: password.clone(),
                bearer_token: bearer_token.clone(),
            })
        }
        Some(StoredRemoteCredential::Gdrive {
            client_id,
            client_secret,
            refresh_token,
            access_token,
            access_token_expires_at,
            account_email,
            encryption_passphrase,
            ..
        }) => {
            if passphrase.is_none() {
                passphrase = encryption_passphrase.clone();
            }
            let runtime_default_cid = std::env::var("HUMA_DEFAULT_GDRIVE_CLIENT_ID").ok();
            let runtime_default_csec = std::env::var("HUMA_DEFAULT_GDRIVE_CLIENT_SECRET").ok();
            let fallback_cid = std::env::var("HUMA_GDRIVE_CLIENT_ID").ok().or_else(|| {
                resolve_default_gdrive_client_id(
                    runtime_default_cid.as_deref(),
                    option_env!("HUMA_DEFAULT_GDRIVE_CLIENT_ID"),
                )
            });
            let fallback_csec = std::env::var("HUMA_GDRIVE_CLIENT_SECRET").ok().or_else(|| {
                resolve_default_gdrive_client_secret(
                    runtime_default_csec.as_deref(),
                    option_env!("HUMA_DEFAULT_GDRIVE_CLIENT_SECRET"),
                )
            });
            RemoteCredentials::GDrive(GDriveCredentials {
                client_id: client_id.clone().or(fallback_cid),
                client_secret: client_secret.clone().or(fallback_csec),
                refresh_token: refresh_token.clone(),
                access_token: access_token.clone(),
                access_token_expires_at: access_token_expires_at.clone(),
                account_email: account_email.clone(),
                api_base_url: None,
                upload_base_url: None,
                token_url: None,
            })
        }
        Some(StoredRemoteCredential::HumaServer {
            bearer_token,
            encryption_passphrase,
        }) => {
            if passphrase.is_none() {
                passphrase = encryption_passphrase.clone();
            }
            RemoteCredentials::HumaServer(HumaServerCredentials {
                bearer_token: Some(bearer_token.clone()),
            })
        }
        None => RemoteCredentials::None,
    };

    Ok(ResolvedRemoteSpec {
        name: resolved_name,
        kind,
        url,
        org_id,
        config: storage_cfg,
        credentials: storage_creds,
        hydration_mode,
        encryption_passphrase: passphrase,
        enc_tier,
        quota_policy,
    })
}

fn map_storage_err(err: StorageError) -> IpcError {
    IpcError::with_detail(err.error_code(), err.to_string(), "")
}

fn resolve_device_id_from_paths(paths: &HumaPaths) -> String {
    if paths.config_path.is_file() {
        if let Ok(root) = read_json_object(&paths.config_path) {
            if let Some(id) = root
                .get("deviceId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return sanitize_device_id(id);
            }
        }
    }
    default_device_id()
}

fn extract_huma_server_token(spec: &ResolvedRemoteSpec) -> IpcResult<String> {
    match &spec.credentials {
        RemoteCredentials::HumaServer(hc) => hc
            .bearer_token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .ok_or_else(|| {
                IpcError::new(
                    "AUTH_REQUIRED",
                    format!(
                        "Huma Enterprise Server remote \"{}\" requires a Bearer token.",
                        spec.name
                    ),
                )
            }),
        _ => Err(IpcError::new(
            "AUTH_REQUIRED",
            format!(
                "Huma Enterprise Server remote \"{}\" requires a Bearer token.",
                spec.name
            ),
        )),
    }
}

/// Returns `true` when the target (or default) remote is a Mode B `huma-server` endpoint.
pub fn is_mode_b_remote(paths: &HumaPaths, remote_name: Option<&str>) -> IpcResult<bool> {
    let spec = resolve_remote_spec(paths, remote_name)?;
    Ok(spec.kind == "huma-server")
}

/// Returns an explicitly configured enterprise `OrgId` when the default remote is `huma-server`
/// and defines `orgId` or `accountId`.
pub fn default_remote_org_id(paths: &HumaPaths) -> Option<OrgId> {
    let spec = resolve_remote_spec(paths, None).ok()?;
    if spec.kind != "huma-server" {
        return None;
    }
    spec.org_id.as_deref().and_then(|raw| OrgId::new(raw).ok())
}

async fn build_mode_b_cipher_mode(
    spec: &ResolvedRemoteSpec,
    device_id: &str,
    project_id: Option<&str>,
    db: Option<&V2Database>,
) -> IpcResult<CipherMode> {
    let tier = spec
        .enc_tier
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let passphrase = spec
        .encryption_passphrase
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    match tier {
        Some("enterprise-kms") | Some("enterprise_kms") | Some("kms") => {
            Ok(CipherMode::enterprise_kms())
        }
        Some("none") => Ok(CipherMode::Plaintext),
        Some("e2ee-passphrase") | Some("e2ee_passphrase") | Some("e2ee") => {
            let Some(pass) = passphrase else {
                return Err(IpcError::new(
                    "ENCRYPTION_KEY_REQUIRED",
                    format!(
                        "Remote \"{}\" uses e2ee-passphrase encryption but no passphrase is stored.",
                        spec.name
                    ),
                ));
            };
            build_mode_b_passphrase_cipher(spec, device_id, project_id, pass, db).await
        }
        Some("e2ee-x25519") | Some("e2ee_x25519") => Err(IpcError::new(
            "UNSUPPORTED_ENCRYPTION_TIER",
            format!(
                "Remote \"{}\" uses e2ee-x25519 encryption, which requires an X25519 keypair not yet provisioned in Desktop credentials.",
                spec.name
            ),
        )),
        None => {
            if let Some(pass) = passphrase {
                build_mode_b_passphrase_cipher(spec, device_id, project_id, pass, db).await
            } else {
                Ok(CipherMode::Plaintext)
            }
        }
        Some(other) => Err(IpcError::invalid_input(format!(
            "Unsupported encryption tier \"{other}\" on remote \"{}\".",
            spec.name
        ))),
    }
}

async fn build_mode_b_passphrase_cipher(
    spec: &ResolvedRemoteSpec,
    device_id: &str,
    project_id: Option<&str>,
    passphrase: &str,
    db: Option<&V2Database>,
) -> IpcResult<CipherMode> {
    let bootstrap_pid = project_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(GLOBAL_PROJECT_ID);
    let bootstrap_catalog = build_mode_b_catalog_from_spec(
        spec,
        device_id,
        bootstrap_pid,
        CipherMode::Plaintext,
        None,
    )?;
    let effective_project_id = project_id
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != GLOBAL_PROJECT_ID);

    let (cipher_mode, _canonical_meta) = resolve_mode_b_passphrase_cipher(
        &bootstrap_catalog,
        passphrase,
        effective_project_id,
        db,
        None,
    )
    .await
    .map_err(map_storage_err)?;

    Ok(cipher_mode)
}

fn build_mode_b_catalog_from_spec(
    spec: &ResolvedRemoteSpec,
    device_id: &str,
    project_id: &str,
    cipher_mode: CipherMode,
    timeout_secs: Option<u64>,
) -> IpcResult<ModeBServerCatalog> {
    let token = extract_huma_server_token(spec)?;
    let mut cfg = ModeBConfig::new(&spec.url, token, project_id, device_id)
        .with_hydration_mode(spec.hydration_mode)
        .with_cipher_mode(cipher_mode);
    if let Some(ref org) = spec.org_id {
        cfg = cfg.with_org_id(org);
    }
    if let Some(t) = timeout_secs {
        cfg = cfg.with_timeout_secs(t);
    }
    ModeBServerCatalog::new(cfg).map_err(map_storage_err)
}

/// Builds a lightweight Mode B catalog for real-time SSE streaming when the target/default remote
/// is `"huma-server"` (returns `Ok(None)` for Mode A or when no remote is configured).
pub fn build_mode_b_sse_catalog(
    paths: &HumaPaths,
    remote_name: Option<&str>,
) -> IpcResult<Option<(ModeBSseFingerprint, ModeBServerCatalog)>> {
    let spec = match resolve_remote_spec(paths, remote_name) {
        Ok(s) => s,
        Err(err) if err.code == "NOT_FOUND" => return Ok(None),
        Err(err) => return Err(err),
    };
    if spec.kind != "huma-server" {
        return Ok(None);
    }
    let token = extract_huma_server_token(&spec)?;
    let token_hash = hex::encode(Sha256::digest(token.as_bytes()));
    let device_id = resolve_device_id_from_paths(paths);
    let catalog = build_mode_b_catalog_from_spec(
        &spec,
        &device_id,
        GLOBAL_PROJECT_ID,
        CipherMode::Plaintext,
        Some(30),
    )?;
    let fp = ModeBSseFingerprint {
        remote_name: spec.name,
        server_url: catalog.server_url().to_string(),
        bearer_token_hash: token_hash,
        org_id: spec.org_id,
    };
    Ok(Some((fp, catalog)))
}

/// Builds a Mode B catalog for optional Enterprise KMS server-side search (`GET /v2/search`).
/// Returns `Ok(None)` when the target/default remote is not `"huma-server"`, or
/// `Ok(Some((remote_name, catalog, allows_server_search)))` where `allows_server_search` is
/// `true` ONLY for `"enterprise-kms"` remotes (Zero-Knowledge E2EE never queries server search).
pub fn build_mode_b_search_catalog(
    paths: &HumaPaths,
    engine: &V2Engine,
    remote_name: Option<&str>,
) -> IpcResult<Option<(String, ModeBServerCatalog, bool)>> {
    let spec = match resolve_remote_spec(paths, remote_name) {
        Ok(s) => s,
        Err(err) if err.code == "NOT_FOUND" => return Ok(None),
        Err(err) => return Err(err),
    };
    if spec.kind != "huma-server" {
        return Ok(None);
    }
    let allows_server_search = matches!(
        spec.enc_tier.as_deref().map(str::trim),
        Some("enterprise-kms") | Some("enterprise_kms") | Some("kms")
    );
    let cipher_mode = if allows_server_search {
        CipherMode::enterprise_kms()
    } else {
        CipherMode::Plaintext
    };
    let device_id = engine.resolve_device_id();
    let catalog = build_mode_b_catalog_from_spec(
        &spec,
        &device_id,
        GLOBAL_PROJECT_ID,
        cipher_mode,
        Some(15),
    )?;
    Ok(Some((spec.name, catalog, allows_server_search)))
}

/// Builds a ready-to-use `ModeBSyncEngine` directly from `config.json` + `0600 credentials.json`.
pub async fn build_mode_b_engine(
    paths: &HumaPaths,
    engine: &V2Engine,
    remote_name: Option<&str>,
    project_id: Option<&str>,
) -> IpcResult<(String, ModeBSyncEngine, HydrationMode)> {
    let spec = resolve_remote_spec(paths, remote_name)?;
    if spec.kind != "huma-server" {
        return Err(IpcError::new(
            "UNSUPPORTED_MODE",
            format!(
                "Remote \"{}\" is a Mode A ({}) remote, not a Mode B huma-server endpoint.",
                spec.name, spec.kind
            ),
        ));
    }
    let (db, _cas, clock) = engine.open_store()?;
    let device_id = engine.resolve_device_id();
    let cipher_mode = build_mode_b_cipher_mode(&spec, &device_id, project_id, Some(&db)).await?;
    let pid = project_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(GLOBAL_PROJECT_ID);
    let catalog = Arc::new(build_mode_b_catalog_from_spec(
        &spec,
        &device_id,
        pid,
        cipher_mode,
        None,
    )?);
    let sync_engine =
        ModeBSyncEngine::with_remote_name(catalog, spec.name.clone()).with_clock(clock);
    Ok((spec.name, sync_engine, spec.hydration_mode))
}

const MODE_B_ORG_DISCOVERY_SCOPE_TYPE: &str = "server_project";
const MODE_B_ORG_DISCOVERY_SCOPE_KEY: &str = "*";

async fn discover_mode_b_remote_projects(
    catalog: &ModeBServerCatalog,
    db: &V2Database,
    remote_name: &str,
) -> IpcResult<(BTreeSet<String>, u64)> {
    let initial_seq = db
        .get_sync_cursor(
            remote_name,
            MODE_B_ORG_DISCOVERY_SCOPE_TYPE,
            MODE_B_ORG_DISCOVERY_SCOPE_KEY,
        )
        .map_err(map_core_err)?
        .and_then(|c| c.cursor_value.parse::<u64>().ok())
        .unwrap_or(0);

    let mut current_seq = initial_seq;
    let mut projects = BTreeSet::new();

    loop {
        let page = catalog
            .pull_events_page(None, current_seq, Some(catalog.pull_page_limit()))
            .await
            .map_err(map_storage_err)?;

        for pid in page.updated_cursors.server_project_cursors.keys() {
            projects.insert(pid.clone());
        }
        for ev in &page.events {
            match &ev.payload {
                HwalEventPayload::ProjectUpsert { project_id, .. }
                | HwalEventPayload::SessionUpsert { project_id, .. }
                | HwalEventPayload::HeadAdvance { project_id, .. } => {
                    projects.insert(project_id.to_string());
                }
                HwalEventPayload::TagDelta { .. } => {}
            }
        }

        let next_seq = page
            .updated_cursors
            .server_project_cursors
            .values()
            .filter_map(|v| v.parse::<u64>().ok())
            .max()
            .unwrap_or(current_seq);

        let progressed = next_seq > current_seq;
        current_seq = current_seq.max(next_seq);

        if !page.has_more || !progressed {
            break;
        }
    }

    Ok((projects, current_seq))
}

fn persist_mode_b_discovery_cursor(
    db: &V2Database,
    remote_name: &str,
    seq: u64,
) -> IpcResult<()> {
    if seq == 0 {
        return Ok(());
    }
    let prev = db
        .get_sync_cursor(
            remote_name,
            MODE_B_ORG_DISCOVERY_SCOPE_TYPE,
            MODE_B_ORG_DISCOVERY_SCOPE_KEY,
        )
        .map_err(map_core_err)?
        .and_then(|c| c.cursor_value.parse::<u64>().ok())
        .unwrap_or(0);
    if seq <= prev {
        return Ok(());
    }
    db.upsert_sync_cursor(&SyncCursorRecord {
        remote_name: remote_name.to_string(),
        scope_type: MODE_B_ORG_DISCOVERY_SCOPE_TYPE.to_string(),
        scope_key: MODE_B_ORG_DISCOVERY_SCOPE_KEY.to_string(),
        cursor_value: seq.to_string(),
        updated_at: Utc::now().to_rfc3339(),
    })
    .map_err(map_core_err)
}

fn collect_pending_outbox_projects(
    db: &V2Database,
    remote_name: &str,
) -> IpcResult<BTreeSet<String>> {
    let pending = db
        .list_pending_outbox_events(remote_name, false, usize::MAX)
        .map_err(map_core_err)?;
    let mut projects = BTreeSet::new();
    for rec in pending {
        let Some(ev) = outbox_record_to_hwal_event(&rec).map_err(map_core_err)? else {
            continue;
        };
        match &ev.payload {
            HwalEventPayload::ProjectUpsert { project_id, .. }
            | HwalEventPayload::SessionUpsert { project_id, .. }
            | HwalEventPayload::HeadAdvance { project_id, .. } => {
                projects.insert(project_id.to_string());
            }
            HwalEventPayload::TagDelta { session_id, .. } => {
                if let Ok(Some(sess)) = db.get_session(*session_id) {
                    projects.insert(sess.project_id.to_string());
                }
            }
        }
    }
    Ok(projects)
}

fn count_uncached_pending_objects_for_project(
    db: &V2Database,
    remote_name: &str,
    project_id: &str,
) -> (usize, usize) {
    let Ok(pending) = db.list_pending_outbox_events(remote_name, false, usize::MAX) else {
        return (0, 0);
    };
    let mut packs: HashSet<ContentHash> = HashSet::new();
    let mut chunks: HashSet<ContentHash> = HashSet::new();
    for rec in pending {
        let Ok(Some(ev)) = outbox_record_to_hwal_event(&rec) else {
            continue;
        };
        if let HwalEventPayload::HeadAdvance {
            project_id: pid,
            pack_hash,
            required_chunks,
            ..
        } = ev.payload
        {
            if pid.as_str() != project_id {
                continue;
            }
            if !db
                .has_remote_object(remote_name, "pack", pack_hash.as_str())
                .unwrap_or(false)
            {
                packs.insert(pack_hash);
            }
            for ch in required_chunks {
                if !db
                    .has_remote_object(remote_name, "chunk", ch.as_str())
                    .unwrap_or(false)
                {
                    chunks.insert(ch);
                }
            }
        }
    }
    (packs.len(), chunks.len())
}

/// Normalizes placeholder `org_id = "local"` on pending `project_upsert` outbox rows for
/// `project_id` to the enterprise server's caller `org_id`, while strictly preserving any
/// explicit non-`"local"` tenant `org_id` so cross-tenant isolation cannot be bypassed.
async fn normalize_local_org_id_for_mode_b_push(
    catalog: &ModeBServerCatalog,
    db: &V2Database,
    remote_name: &str,
    project_id: &str,
) -> IpcResult<()> {
    let pending = db
        .list_pending_outbox_events(remote_name, false, usize::MAX)
        .map_err(map_core_err)?;

    let local_org = OrgId::local();
    let mut rows_to_rewrite: Vec<(String, HwalEventPayload)> = Vec::new();
    for rec in pending {
        if rec.event_type != "project_upsert" {
            continue;
        }
        let Some(ev) = outbox_record_to_hwal_event(&rec).map_err(map_core_err)? else {
            continue;
        };
        if let HwalEventPayload::ProjectUpsert {
            project_id: ref pid,
            ref org_id,
            ..
        } = ev.payload
        {
            if pid.as_str() == project_id && org_id == &local_org {
                rows_to_rewrite.push((rec.event_id.to_string(), ev.payload));
            }
        }
    }

    if rows_to_rewrite.is_empty() {
        return Ok(());
    }

    let target_org = match catalog.config().org_id.as_deref() {
        Some(raw) => OrgId::new(raw).map_err(map_core_err)?,
        None => {
            let probe = catalog
                .presign_objects_for_project(project_id, PresignOp::Put, &[], None)
                .await
                .map_err(map_storage_err)?;
            probe.org_id
        }
    };

    if target_org == local_org {
        return Ok(());
    }

    let mut rewritten_json: Vec<(String, String)> = Vec::with_capacity(rows_to_rewrite.len());
    for (event_id, mut payload) in rows_to_rewrite {
        if let HwalEventPayload::ProjectUpsert { ref mut org_id, .. } = payload {
            *org_id = target_org.clone();
        }
        let json_str = serde_json::to_string(&payload)?;
        rewritten_json.push((event_id, json_str));
    }

    let pid_owned = project_id.to_string();
    let org_str = target_org.to_string();
    db.with_raw_connection(|conn| {
        let mut stmt =
            conn.prepare("UPDATE outbox_events SET payload_json = ?1 WHERE event_id = ?2")?;
        for (event_id, payload_json) in &rewritten_json {
            stmt.execute(rusqlite::params![payload_json, event_id])?;
        }
        conn.execute(
            "UPDATE projects SET org_id = ?1 WHERE project_id = ?2 AND org_id = 'local'",
            rusqlite::params![&org_str, &pid_owned],
        )?;
        Ok(())
    })
    .map_err(map_core_err)
}

async fn build_vault_encryption_config(
    store: &Arc<dyn ObjectStore>,
    passphrase: Option<&str>,
    enc_tier: Option<&str>,
) -> IpcResult<VaultEncryptionConfig> {
    let Some(pass) = passphrase.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(VaultEncryptionConfig::Plaintext);
    };
    if enc_tier == Some("none") {
        return Ok(VaultEncryptionConfig::Plaintext);
    }

    let provider = PassphraseKeyProvider::new(pass)
        .map_err(|e| IpcError::internal(format!("Failed initializing E2EE key provider: {e}")))?;

    // If the remote already has v2/vault.json with wrapped DEK metadata, import it so we unwrap with the vault's salt!
    let temp_catalog = ModeACatalog::new(Arc::clone(store));
    if let Ok(Some(manifest)) = temp_catalog.fetch_vault_manifest().await {
        if !manifest.vault_keys.is_empty() {
            provider.import_key_metas(manifest.vault_keys.clone());
        }
    }

    let key_scope = KeyScope::Vault("default".to_string());
    // Ensure an active Vault DEK exists and export its metadata so initial vault.json embeds wrapped DEKs
    let _ = provider
        .active_dek(&key_scope)
        .await
        .map_err(|e| IpcError::internal(format!("Failed provisioning Vault DEK: {e}")))?;
    let metas = provider.export_key_metas();
    let provider_arc: Arc<dyn KeyProvider> = Arc::new(provider);

    Ok(VaultEncryptionConfig::encrypted(
        provider_arc,
        key_scope,
        EncTier::E2eePassphrase,
        Some("passphrase".to_string()),
    )
    .with_vault_keys(metas))
}

/// Builds a ready-to-use `ModeASyncEngine` directly from `config.json` + `0600 credentials.json`.
pub async fn build_mode_a_engine(
    paths: &HumaPaths,
    remote_name: Option<&str>,
) -> IpcResult<(String, ModeASyncEngine, HydrationMode)> {
    let spec = resolve_remote_spec(paths, remote_name)?;
    if spec.kind == "huma-server" {
        return Err(IpcError::new(
            "UNSUPPORTED_MODE",
            format!(
                "Remote \"{}\" is a Mode B huma-server endpoint; use Mode B catalog sync.",
                spec.name
            ),
        ));
    }
    let store = create_object_store(&spec.config, &spec.credentials).map_err(map_storage_err)?;
    let enc = build_vault_encryption_config(
        &store,
        spec.encryption_passphrase.as_deref(),
        spec.enc_tier.as_deref(),
    )
    .await?;
    let catalog = Arc::new(ModeACatalog::with_encryption(store, enc));
    Ok((spec.name, ModeASyncEngine::new(catalog), spec.hydration_mode))
}

/// Verifies remote reachability directly in pure Rust (`ObjectStore::verify()` for Mode A,
/// or `ModeBServerCatalog::health()` + authenticated `/v2/sync/pull?limit=1` probe for Mode B).
pub async fn verify_remote(
    paths: &HumaPaths,
    name: Option<String>,
) -> IpcResult<VerifyRemoteResponse> {
    let spec = resolve_remote_spec(paths, name.as_deref())?;

    if spec.kind == "huma-server" {
        let device_id = resolve_device_id_from_paths(paths);
        let catalog = match build_mode_b_catalog_from_spec(
            &spec,
            &device_id,
            GLOBAL_PROJECT_ID,
            CipherMode::Plaintext,
            Some(15),
        ) {
            Ok(c) => c,
            Err(err) => {
                return Ok(VerifyRemoteResponse {
                    remote: spec.name,
                    kind: spec.kind,
                    url: spec.url,
                    ok: false,
                    message: Some(strip_ansi_escapes(&err.message)),
                });
            }
        };

        let health = match catalog.health().await {
            Ok(report) => report,
            Err(err) => {
                return Ok(VerifyRemoteResponse {
                    remote: spec.name,
                    kind: spec.kind,
                    url: spec.url,
                    ok: false,
                    message: Some(strip_ansi_escapes(&err.to_string())),
                });
            }
        };

        if !health.ok {
            return Ok(VerifyRemoteResponse {
                remote: spec.name,
                kind: health.kind.as_str().to_string(),
                url: spec.url,
                ok: false,
                message: health
                    .details
                    .or_else(|| Some("Huma Enterprise Server reported unhealthy".to_string())),
            });
        }

        return match catalog.pull_events_page(None, 0, Some(1)).await {
            Ok(_) => {
                let detail = health.details.unwrap_or_else(|| {
                    format!("Huma Enterprise Server healthy ({}ms)", health.latency_ms)
                });
                Ok(VerifyRemoteResponse {
                    remote: spec.name,
                    kind: health.kind.as_str().to_string(),
                    url: spec.url,
                    ok: true,
                    message: Some(format!("{detail} — Bearer token authenticated")),
                })
            }
            Err(err) => Ok(VerifyRemoteResponse {
                remote: spec.name,
                kind: health.kind.as_str().to_string(),
                url: spec.url,
                ok: false,
                message: Some(strip_ansi_escapes(&err.to_string())),
            }),
        };
    }

    let store = match create_object_store(&spec.config, &spec.credentials) {
        Ok(s) => s,
        Err(err) => {
            return Ok(VerifyRemoteResponse {
                remote: spec.name,
                kind: spec.kind,
                url: spec.url,
                ok: false,
                message: Some(strip_ansi_escapes(&err.to_string())),
            });
        }
    };

    match store.verify().await {
        Ok(report) => Ok(VerifyRemoteResponse {
            remote: spec.name,
            kind: report.kind.as_str().to_string(),
            url: spec.url,
            ok: report.ok,
            message: report.details.or_else(|| {
                Some(format!(
                    "Verified {} ({}ms)",
                    report.kind.as_str(),
                    report.latency_ms
                ))
            }),
        }),
        Err(err) => Ok(VerifyRemoteResponse {
            remote: spec.name,
            kind: spec.kind,
            url: spec.url,
            ok: false,
            message: Some(strip_ansi_escapes(&err.to_string())),
        }),
    }
}

/// Pulls Mode A or Mode B (`huma-server`) updates into local SQLite + CAS, streaming live
/// [`PullProgress`] updates when `on_pull_progress` is provided.
pub async fn pull_remote_with_progress(
    paths: &HumaPaths,
    engine: &V2Engine,
    remote_name: Option<&str>,
    on_pull_progress: Option<PullProgressCallback>,
) -> IpcResult<(String, PullReport)> {
    let spec = resolve_remote_spec(paths, remote_name)?;
    let (db, cas, clock) = engine.open_store()?;

    if spec.kind == "huma-server" {
        if let Some(ref cb) = on_pull_progress {
            cb(PullProgress {
                stage: "listing".to_string(),
                ..PullProgress::default()
            });
        }
        let (resolved_name, sync_engine, hydration_mode) =
            build_mode_b_engine(paths, engine, Some(&spec.name), None).await?;
        let (remote_projects, max_discovered_seq) =
            discover_mode_b_remote_projects(sync_engine.catalog(), &db, &resolved_name).await?;

        let total_waves = remote_projects.len();
        let mut combined = PullReport {
            hydration_mode,
            ..PullReport::default()
        };
        for (idx, pid) in remote_projects.iter().enumerate() {
            if let Some(ref cb) = on_pull_progress {
                cb(PullProgress {
                    stage: "downloading-packs".to_string(),
                    completed_waves: idx,
                    total_waves,
                    completed_objects: combined.packs_downloaded + combined.chunks_downloaded,
                    total_objects: combined.packs_downloaded + combined.chunks_downloaded,
                    downloaded_bytes: 0,
                    total_bytes: 0,
                    pulled_events: combined.events_pulled,
                    pulled_sessions: combined.heads_advanced,
                    pulled_turns: combined.turns_indexed,
                    remote_devices: 0,
                });
            }
            let rep = sync_engine
                .pull_remote_with_hydration(&db, &cas, pid, hydration_mode)
                .await
                .map_err(map_storage_err)?;
            combined.events_pulled += rep.pulled_events;
            combined.packs_downloaded += rep.packs_downloaded;
            combined.chunks_downloaded += rep.chunks_downloaded;
            combined.turns_indexed += rep.turns_indexed;
            combined.snapshots_indexed += rep.snapshots_indexed;
            combined.heads_advanced += rep.heads_advanced;
            combined.drift_warnings.extend(rep.drift_warnings);
            if let Some(ref cb) = on_pull_progress {
                let objs = combined.packs_downloaded + combined.chunks_downloaded;
                cb(PullProgress {
                    stage: "applying".to_string(),
                    completed_waves: idx + 1,
                    total_waves,
                    completed_objects: objs,
                    total_objects: objs,
                    downloaded_bytes: 0,
                    total_bytes: 0,
                    pulled_events: combined.events_pulled,
                    pulled_sessions: combined.heads_advanced,
                    pulled_turns: combined.turns_indexed,
                    remote_devices: 0,
                });
            }
        }
        persist_mode_b_discovery_cursor(&db, &resolved_name, max_discovered_seq)?;
        return Ok((resolved_name, combined));
    }

    let (resolved_name, sync_engine, hydration_mode) =
        build_mode_a_engine(paths, Some(&spec.name)).await?;
    let report = sync_engine
        .pull_and_apply_with_progress(
            &db,
            &cas,
            &clock,
            &resolved_name,
            hydration_mode,
            on_pull_progress,
        )
        .await
        .map_err(map_storage_err)?;
    Ok((resolved_name, report))
}

/// Pulls Mode A or Mode B (`huma-server`) updates into local SQLite + CAS.
pub async fn pull_remote(
    paths: &HumaPaths,
    engine: &V2Engine,
    remote_name: Option<&str>,
) -> IpcResult<(String, PullReport)> {
    pull_remote_with_progress(paths, engine, remote_name, None).await
}

/// Pushes pending local outbox events to a Mode A or Mode B (`huma-server`) remote.
pub async fn push_remote(
    paths: &HumaPaths,
    engine: &V2Engine,
    remote_name: Option<&str>,
) -> IpcResult<(String, PushReport)> {
    let spec = resolve_remote_spec(paths, remote_name)?;
    let (db, cas, _clock) = engine.open_store()?;

    if spec.kind == "huma-server" {
        let (resolved_name, sync_engine, _hydration_mode) =
            build_mode_b_engine(paths, engine, Some(&spec.name), None).await?;
        let pending_projects = collect_pending_outbox_projects(&db, &resolved_name)?;

        let mut combined = PushReport::default();
        let mut max_seq: Option<u64> = None;

        for pid in &pending_projects {
            normalize_local_org_id_for_mode_b_push(
                sync_engine.catalog(),
                &db,
                &resolved_name,
                pid,
            )
            .await?;

            for _ in 0..1000 {
                let (uncached_packs, _) =
                    count_uncached_pending_objects_for_project(&db, &resolved_name, pid);
                let rep = sync_engine
                    .push_pending(&db, &cas, pid)
                    .await
                    .map_err(map_storage_err)?;
                if rep.pushed_events == 0 {
                    break;
                }
                let p_up = rep.uploaded_objects.min(uncached_packs);
                let c_up = rep.uploaded_objects.saturating_sub(p_up);
                combined.events_pushed += rep.pushed_events;
                combined.packs_uploaded += p_up;
                combined.chunks_uploaded += c_up;
                combined.packs_skipped_cached += rep.deduped_objects;
                combined.wire_bytes_uploaded += rep.wire_bytes_uploaded;
                if let Some(seq) = rep.server_seq {
                    max_seq = Some(max_seq.map_or(seq, |cur| cur.max(seq)));
                }
            }
        }
        combined.wal_cursor = max_seq.map(|s| format!("server_seq:{s}"));
        if combined.events_pushed > 0 || combined.wire_bytes_uploaded > 0 {
            invalidate_quota_cache(paths, &resolved_name);
        }
        return Ok((resolved_name, combined));
    }

    let (resolved_name, sync_engine, _hydration_mode) =
        build_mode_a_engine(paths, Some(&spec.name)).await?;
    let (pending_before, _) = db.count_pending_outbox(&resolved_name).unwrap_or((0, 0));
    // Plan C (`v2.1.0`): `PushOptions::new` enables `use_packfiles: true` by default so cloud
    // pushes upload consolidated `HPAK1` `.hpak` containers instead of thousands of loose objects.
    let push_opts = PushOptions::new(engine.resolve_device_id());
    let report = match sync_engine
        .push_pending(&db, &cas, &resolved_name, &push_opts)
        .await
    {
        Ok(rep) => rep,
        Err(err) => {
            let (pending_after, _) = db
                .count_pending_outbox(&resolved_name)
                .unwrap_or((pending_before, 0));
            if pending_after < pending_before {
                invalidate_quota_cache(paths, &resolved_name);
            }
            return Err(map_storage_err(err));
        }
    };
    if report.events_pushed > 0 || report.wire_bytes_uploaded > 0 {
        invalidate_quota_cache(paths, &resolved_name);
    }
    Ok((resolved_name, report))
}

async fn sync_remote_bidirectional_inner(
    paths: &HumaPaths,
    engine: &V2Engine,
    spec: &ResolvedRemoteSpec,
    on_pull_progress: Option<PullProgressCallback>,
    on_push_progress: Option<PushProgressCallback>,
) -> IpcResult<BidirectionalSyncReport> {
    let (db, cas, clock) = engine.open_store()?;

    if spec.kind == "huma-server" {
        if let Some(ref cb) = on_pull_progress {
            cb(PullProgress {
                stage: "listing".to_string(),
                ..PullProgress::default()
            });
        }
        let (resolved_name, sync_engine, hydration_mode) =
            build_mode_b_engine(paths, engine, Some(&spec.name), None).await?;
        let (remote_projects, max_discovered_seq) =
            discover_mode_b_remote_projects(sync_engine.catalog(), &db, &resolved_name).await?;
        let pending_projects = collect_pending_outbox_projects(&db, &resolved_name)?;
        let pull_only_projects: Vec<String> = remote_projects
            .difference(&pending_projects)
            .cloned()
            .collect();
        let push_projects: Vec<String> = pending_projects.iter().cloned().collect();

        let mut pull_rep = PullReport {
            hydration_mode,
            ..PullReport::default()
        };
        let mut push_rep = PushReport::default();
        let mut max_seq: Option<u64> = None;

        // 1. Pull remote-only projects first (monotonic `"pulling"` phase).
        let pull_total_waves = pull_only_projects.len();
        for (idx, pid) in pull_only_projects.iter().enumerate() {
            if let Some(ref cb) = on_pull_progress {
                let objs = pull_rep.packs_downloaded + pull_rep.chunks_downloaded;
                cb(PullProgress {
                    stage: "downloading-packs".to_string(),
                    completed_waves: idx,
                    total_waves: pull_total_waves,
                    completed_objects: objs,
                    total_objects: objs,
                    downloaded_bytes: 0,
                    total_bytes: 0,
                    pulled_events: pull_rep.events_pulled,
                    pulled_sessions: pull_rep.heads_advanced,
                    pulled_turns: pull_rep.turns_indexed,
                    remote_devices: 0,
                });
            }
            let rep = sync_engine
                .pull_remote_with_hydration(&db, &cas, pid, hydration_mode)
                .await
                .map_err(map_storage_err)?;
            pull_rep.events_pulled += rep.pulled_events;
            pull_rep.packs_downloaded += rep.packs_downloaded;
            pull_rep.chunks_downloaded += rep.chunks_downloaded;
            pull_rep.turns_indexed += rep.turns_indexed;
            pull_rep.snapshots_indexed += rep.snapshots_indexed;
            pull_rep.heads_advanced += rep.heads_advanced;
            pull_rep.drift_warnings.extend(rep.drift_warnings);
            if let Some(ref cb) = on_pull_progress {
                let objs = pull_rep.packs_downloaded + pull_rep.chunks_downloaded;
                cb(PullProgress {
                    stage: "applying".to_string(),
                    completed_waves: idx + 1,
                    total_waves: pull_total_waves,
                    completed_objects: objs,
                    total_objects: objs,
                    downloaded_bytes: 0,
                    total_bytes: 0,
                    pulled_events: pull_rep.events_pulled,
                    pulled_sessions: pull_rep.heads_advanced,
                    pulled_turns: pull_rep.turns_indexed,
                    remote_devices: 0,
                });
            }
        }

        // 2. Sync & push projects with pending local outbox (`"uploading"` phase).
        if !push_projects.is_empty() {
            let total_waves = push_projects.len().max(1);
            if let Some(ref cb) = on_push_progress {
                cb(PushProgress {
                    remote_name: resolved_name.clone(),
                    stage: "preparing".to_string(),
                    completed_objects: 0,
                    total_objects: 0,
                    completed_bytes: 0,
                    total_bytes: 0,
                    completed_events: 0,
                    total_events: 0,
                    wave_index: 0,
                    total_waves,
                    detail: Some(format!("Preparing sync for {}", resolved_name)),
                });
            }

            for (idx, pid) in push_projects.iter().enumerate() {
                let wave_num = idx + 1;
                normalize_local_org_id_for_mode_b_push(
                    sync_engine.catalog(),
                    &db,
                    &resolved_name,
                    pid,
                )
                .await?;
                if let Some(ref cb) = on_push_progress {
                    cb(PushProgress {
                        remote_name: resolved_name.clone(),
                        stage: "uploading".to_string(),
                        completed_objects: push_rep.packs_uploaded + push_rep.chunks_uploaded,
                        total_objects: push_rep.packs_uploaded + push_rep.chunks_uploaded,
                        completed_bytes: push_rep.wire_bytes_uploaded,
                        total_bytes: push_rep.wire_bytes_uploaded,
                        completed_events: push_rep.events_pushed,
                        total_events: push_rep.events_pushed,
                        wave_index: wave_num,
                        total_waves,
                        detail: Some(format!("Syncing project {wave_num}/{total_waves}")),
                    });
                }
                let (uncached_packs, _) =
                    count_uncached_pending_objects_for_project(&db, &resolved_name, pid);
                let rep = sync_engine
                    .sync_once(&db, &cas, pid)
                    .await
                    .map_err(map_storage_err)?;

                pull_rep.events_pulled += rep.pulled_events;
                pull_rep.packs_downloaded += rep.downloaded_objects;
                pull_rep.turns_indexed += rep.turns_indexed;
                pull_rep.snapshots_indexed += rep.snapshots_indexed;
                pull_rep.heads_advanced += rep.heads_advanced;

                let p_up = rep.uploaded_objects.min(uncached_packs);
                let c_up = rep.uploaded_objects.saturating_sub(p_up);
                push_rep.events_pushed += rep.pushed_events;
                push_rep.packs_uploaded += p_up;
                push_rep.chunks_uploaded += c_up;
                push_rep.packs_skipped_cached += rep.deduped_objects;
                push_rep.wire_bytes_uploaded += rep.wire_bytes_uploaded;
                if rep.server_seq > 0 {
                    max_seq = Some(max_seq.map_or(rep.server_seq, |cur| cur.max(rep.server_seq)));
                }

                // Drain any additional outbox batches (>500 events) for this project
                if rep.pushed_events > 0 {
                    for _ in 0..999 {
                        let (extra_packs, _) =
                            count_uncached_pending_objects_for_project(&db, &resolved_name, pid);
                        let extra = sync_engine
                            .push_pending(&db, &cas, pid)
                            .await
                            .map_err(map_storage_err)?;
                        if extra.pushed_events == 0 {
                            break;
                        }
                        let ep = extra.uploaded_objects.min(extra_packs);
                        let ec = extra.uploaded_objects.saturating_sub(ep);
                        push_rep.events_pushed += extra.pushed_events;
                        push_rep.packs_uploaded += ep;
                        push_rep.chunks_uploaded += ec;
                        push_rep.packs_skipped_cached += extra.deduped_objects;
                        push_rep.wire_bytes_uploaded += extra.wire_bytes_uploaded;
                        if let Some(seq) = extra.server_seq {
                            max_seq = Some(max_seq.map_or(seq, |cur| cur.max(seq)));
                        }
                    }
                }

                if let Some(ref cb) = on_push_progress {
                    cb(PushProgress {
                        remote_name: resolved_name.clone(),
                        stage: "committing".to_string(),
                        completed_objects: push_rep.packs_uploaded + push_rep.chunks_uploaded,
                        total_objects: push_rep.packs_uploaded + push_rep.chunks_uploaded,
                        completed_bytes: push_rep.wire_bytes_uploaded,
                        total_bytes: push_rep.wire_bytes_uploaded,
                        completed_events: push_rep.events_pushed,
                        total_events: push_rep.events_pushed,
                        wave_index: wave_num,
                        total_waves,
                        detail: Some(format!("Committed project {wave_num}/{total_waves}")),
                    });
                }
            }
        }

        persist_mode_b_discovery_cursor(&db, &resolved_name, max_discovered_seq)?;
        push_rep.wal_cursor = max_seq.map(|s| format!("server_seq:{s}"));
        invalidate_quota_cache(paths, &resolved_name);
        return Ok(BidirectionalSyncReport {
            pull: pull_rep,
            push: push_rep,
        });
    }

    let (resolved_name, sync_engine, hydration_mode) =
        build_mode_a_engine(paths, Some(&spec.name)).await?;
    let (pending_before, _) = db.count_pending_outbox(&resolved_name).unwrap_or((0, 0));
    // Plan C (`v2.1.0`): `PushOptions::new` enables `use_packfiles: true` by default.
    let push_opts = PushOptions::new(engine.resolve_device_id());
    let report = match sync_engine
        .sync_with_progress_and_pull(
            &db,
            &cas,
            &clock,
            &resolved_name,
            hydration_mode,
            &push_opts,
            on_pull_progress,
            on_push_progress,
        )
        .await
    {
        Ok(rep) => rep,
        Err(err) => {
            // If earlier waves committed before a later wave failed, invalidate quota cache immediately.
            let (pending_after, _) = db
                .count_pending_outbox(&resolved_name)
                .unwrap_or((pending_before, 0));
            if pending_after < pending_before {
                invalidate_quota_cache(paths, &resolved_name);
            }
            return Err(map_storage_err(err));
        }
    };
    invalidate_quota_cache(paths, &resolved_name);
    Ok(report)
}

/// Runs a full bidirectional sync (`pull` -> `push`) while the caller already holds the
/// per-remote [`RemoteSyncGuard`], streaming live [`PullProgress`] and [`PushProgress`] updates.
pub async fn sync_remote_bidirectional_with_held_guard(
    paths: &HumaPaths,
    engine: &V2Engine,
    remote_name: Option<&str>,
    on_pull_progress: Option<PullProgressCallback>,
    on_push_progress: Option<PushProgressCallback>,
) -> IpcResult<(String, BidirectionalSyncReport)> {
    let spec = resolve_remote_spec(paths, remote_name)?;
    let report = sync_remote_bidirectional_inner(
        paths,
        engine,
        &spec,
        on_pull_progress,
        on_push_progress,
    )
    .await?;
    Ok((spec.name, report))
}

/// Runs a full bidirectional sync (`pull` -> `push`) guarded by the per-remote single-flight
/// [`RemoteSyncGuard`], streaming both [`PullProgress`] and [`PushProgress`] callbacks.
pub async fn sync_remote_bidirectional_with_pull_and_push_progress(
    paths: &HumaPaths,
    engine: &V2Engine,
    remote_name: Option<&str>,
    on_pull_progress: Option<PullProgressCallback>,
    on_push_progress: Option<PushProgressCallback>,
) -> IpcResult<BidirectionalSyncOutcome> {
    let spec = resolve_remote_spec(paths, remote_name)?;
    let Some(_guard) = RemoteSyncGuard::try_acquire(remote_sync_lock_key(paths, &spec.name)) else {
        return Ok(BidirectionalSyncOutcome::AlreadyInProgress {
            remote_name: spec.name,
        });
    };
    let report = sync_remote_bidirectional_inner(
        paths,
        engine,
        &spec,
        on_pull_progress,
        on_push_progress,
    )
    .await?;
    Ok(BidirectionalSyncOutcome::Completed {
        remote_name: spec.name,
        report,
    })
}

/// Runs a full bidirectional sync (`pull` -> `push`) guarded by the per-remote single-flight
/// [`RemoteSyncGuard`]. Immediately returns [`BidirectionalSyncOutcome::AlreadyInProgress`] if
/// another sync is already active for that exact remote, without launching a second transfer.
pub async fn sync_remote_bidirectional_with_progress(
    paths: &HumaPaths,
    engine: &V2Engine,
    remote_name: Option<&str>,
    on_progress: Option<PushProgressCallback>,
) -> IpcResult<BidirectionalSyncOutcome> {
    sync_remote_bidirectional_with_pull_and_push_progress(
        paths,
        engine,
        remote_name,
        None,
        on_progress,
    )
    .await
}

/// Runs a full bidirectional sync (`pull` -> `push`) for Mode A or Mode B (`huma-server`) remotes.
pub async fn sync_remote_bidirectional(
    paths: &HumaPaths,
    engine: &V2Engine,
    remote_name: Option<&str>,
) -> IpcResult<BidirectionalSyncReport> {
    match sync_remote_bidirectional_with_progress(paths, engine, remote_name, None).await? {
        BidirectionalSyncOutcome::Completed { report, .. } => Ok(report),
        BidirectionalSyncOutcome::AlreadyInProgress { .. } => Ok(BidirectionalSyncReport::default()),
    }
}

/// Explicitly compacts Mode A Per-Writer WAL segments into an immutable `.hepoch` baseline (ADR-7).
/// For Mode B `huma-server` remotes, returns a structured `SERVER_MANAGED` message noting that
/// catalog compaction is managed server-side.
pub async fn compact_remote(
    paths: &HumaPaths,
    remote_name: Option<&str>,
    dry_run: bool,
    min_wal_segments: usize,
) -> IpcResult<CompactRemoteResult> {
    let spec = resolve_remote_spec(paths, remote_name)?;
    if spec.kind == "huma-server" {
        return Err(IpcError::with_detail(
            "SERVER_MANAGED",
            format!(
                "Remote \"{}\" is a Mode B huma-server endpoint; huma-server manages catalog compaction server-side.",
                spec.name
            ),
            "Client-side WAL compaction only applies to Mode A object-storage remotes.",
        ));
    }

    let (_resolved_name, sync_engine, _mode) = build_mode_a_engine(paths, Some(&spec.name)).await?;
    let report = sync_engine
        .catalog()
        .compact_explicit(CompactOptions {
            dry_run,
            zstd_level: 9,
            min_wal_segments: min_wal_segments.max(1),
        })
        .await
        .map_err(map_storage_err)?;

    if !dry_run {
        invalidate_quota_cache(paths, &spec.name);
    }

    Ok(CompactRemoteResult {
        dry_run: report.dry_run,
        epoch_id: report.epoch_id,
        wal_segments_compacted: report.wal_segments_compacted,
        events_compacted: report.events_compacted,
        bytes_written: report.bytes_written,
    })
}

/// Explicitly runs Mode A 7-day grace-period garbage collection of superseded WALs & orphan chunks (ADR-7).
/// For Mode B `huma-server` remotes, returns a structured `SERVER_MANAGED` message noting that
/// object garbage collection is managed server-side.
pub async fn gc_remote(
    paths: &HumaPaths,
    remote_name: Option<&str>,
    dry_run: bool,
    grace_days: u32,
    prune_old_wals: bool,
    prune_orphan_chunks: bool,
) -> IpcResult<GcRemoteResult> {
    let spec = resolve_remote_spec(paths, remote_name)?;
    if spec.kind == "huma-server" {
        return Err(IpcError::with_detail(
            "SERVER_MANAGED",
            format!(
                "Remote \"{}\" is a Mode B huma-server endpoint; huma-server manages object garbage collection server-side.",
                spec.name
            ),
            "Client-side object garbage collection only applies to Mode A object-storage remotes.",
        ));
    }

    let (_resolved_name, sync_engine, _mode) = build_mode_a_engine(paths, Some(&spec.name)).await?;
    let report = sync_engine
        .catalog()
        .gc_explicit(GcOptions {
            dry_run,
            grace_period_days: grace_days,
            prune_old_wals,
            prune_orphan_chunks,
        })
        .await
        .map_err(map_storage_err)?;

    if !dry_run {
        invalidate_quota_cache(paths, &spec.name);
    }

    Ok(GcRemoteResult {
        dry_run: report.dry_run,
        wals_deleted: report.wals_deleted,
        chunks_deleted: report.chunks_deleted,
        bytes_reclaimed: report.bytes_reclaimed,
        skipped_within_grace: report.skipped_within_grace,
    })
}

// ---------------------------------------------------------------------------
// Native Pure-Rust Google Drive PKCE OAuth & Cloudflare R2 Setup
// ---------------------------------------------------------------------------

fn open_browser_url(url: &str) -> IpcResult<()> {
    #[cfg(target_os = "macos")]
    let status = std::process::Command::new("/usr/bin/open")
        .arg(url)
        .status()?;
    #[cfg(target_os = "windows")]
    let status = std::process::Command::new("rundll32")
        .args(["url.dll,FileProtocolHandler", url])
        .status()?;
    #[cfg(target_os = "linux")]
    let status = std::process::Command::new("xdg-open").arg(url).status()?;
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    return Err(IpcError::new(
        "UNSUPPORTED",
        "Opening browser for OAuth is unsupported on this OS",
    ));

    if !status.success() {
        return Err(IpcError::internal(format!(
            "Failed to open browser URL (exit {status})"
        )));
    }
    Ok(())
}

fn generate_pkce_verifier() -> String {
    let mut buf = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut buf);
    URL_SAFE_NO_PAD.encode(buf)
}

fn compute_pkce_challenge(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(digest)
}

fn parse_oauth_callback_query(http_req: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let Some(first_line) = http_req.lines().next() else {
        return out;
    };
    let Some(path_and_query) = first_line.split_whitespace().nth(1) else {
        return out;
    };
    if let Ok(parsed) = Url::parse(&format!("http://127.0.0.1{path_and_query}")) {
        for (k, v) in parsed.query_pairs() {
            out.insert(k.into_owned(), v.into_owned());
        }
    }
    out
}

#[cfg(all(test, unix))]
async fn run_rclone_gdrive_oauth(
    rclone_bin: &Path,
    remote_name: &str,
    app_data: bool,
    timeout: Duration,
) -> IpcResult<()> {
    run_rclone_gdrive_oauth_with_cancel(rclone_bin, remote_name, app_data, timeout, None, None)
        .await
}

fn looks_like_rclone_network_failure(detail: &str) -> bool {
    let lower = detail.to_ascii_lowercase();
    lower.contains("i/o timeout")
        || lower.contains("context deadline exceeded")
        || lower.contains("dial tcp")
        || lower.contains("proxyconnect")
        || lower.contains("connection refused")
        || lower.contains("tls handshake timeout")
        || lower.contains("network is unreachable")
}

struct AbortOnDrop<T>(Option<tokio::task::JoinHandle<T>>);

impl<T> AbortOnDrop<T> {
    fn new(handle: tokio::task::JoinHandle<T>) -> Self {
        Self(Some(handle))
    }

    fn abort(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }

    async fn join_until(&mut self, deadline: tokio::time::Instant) -> Option<T> {
        let handle = self.0.as_mut()?;
        match tokio::time::timeout_at(deadline, handle).await {
            Ok(Ok(val)) => {
                self.0 = None;
                Some(val)
            }
            Ok(Err(_)) => {
                self.0 = None;
                None
            }
            Err(_) => {
                self.abort();
                None
            }
        }
    }
}

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.abort();
    }
}

async fn spawn_rclone_oauth_with_etxtbsy_retry<T, F>(
    cancel: &mut Option<&mut GdriveOauthCancelToken>,
    mut spawn_fn: F,
) -> IpcResult<T>
where
    F: FnMut() -> std::io::Result<T>,
{
    let mut attempt = 0usize;
    loop {
        if let Some(tok) = cancel.as_deref() {
            tok.check_cancelled()?;
        }
        match spawn_fn() {
            Ok(child) => return Ok(child),
            Err(e)
                if huma_storage::stores::rclone::is_executable_file_busy(&e)
                    && attempt
                        < huma_storage::stores::rclone::SPAWN_ETXTBSY_BACKOFF_DELAYS.len() =>
            {
                let delay = huma_storage::stores::rclone::SPAWN_ETXTBSY_BACKOFF_DELAYS[attempt];
                attempt += 1;
                run_cancellable(cancel, tokio::time::sleep(delay)).await?;
            }
            Err(e) => {
                return Err(IpcError::with_detail(
                    "RCLONE_ERROR",
                    "Failed launching rclone OAuth",
                    e.to_string(),
                ));
            }
        }
    }
}

async fn run_rclone_gdrive_oauth_with_cancel(
    rclone_bin: &Path,
    remote_name: &str,
    app_data: bool,
    timeout: Duration,
    cancel: Option<&mut GdriveOauthCancelToken>,
    config_proxy: Option<&str>,
) -> IpcResult<()> {
    run_rclone_gdrive_oauth_inner(
        rclone_bin,
        remote_name,
        app_data,
        timeout,
        Duration::from_secs(2),
        cancel,
        config_proxy,
    )
    .await
}

async fn run_rclone_gdrive_oauth_inner(
    rclone_bin: &Path,
    remote_name: &str,
    app_data: bool,
    timeout: Duration,
    pipe_drain_timeout: Duration,
    mut cancel: Option<&mut GdriveOauthCancelToken>,
    config_proxy: Option<&str>,
) -> IpcResult<()> {
    if let Some(tok) = cancel.as_deref() {
        tok.check_cancelled()?;
    }

    let scope_arg = if app_data {
        "scope=drive.appfolder"
    } else {
        "scope=drive.file"
    };

    let mut cmd = tokio::process::Command::new(rclone_bin);
    cmd.args([
        "config",
        "create",
        remote_name,
        "drive",
        scope_arg,
        "config_is_local=true",
        "config_change_team_drive=false",
        "team_drive=",
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .kill_on_drop(true)
    .env("NO_COLOR", "1");

    if std::env::var_os("RCLONE_CONTIMEOUT").is_none() {
        cmd.env("RCLONE_CONTIMEOUT", "20s");
    }
    if std::env::var_os("RCLONE_LOW_LEVEL_RETRIES").is_none() {
        cmd.env("RCLONE_LOW_LEVEL_RETRIES", "3");
    }
    let active_proxy =
        huma_storage::proxy::apply_proxy_env_to_tokio_command(&mut cmd, config_proxy, true);

    // Re-check immediately before spawning (and across any transient Unix ETXTBSY retries) in case
    // cancel fired while resolving OS system proxy or waiting on backoff.
    let mut child = spawn_rclone_oauth_with_etxtbsy_retry(&mut cancel, || cmd.spawn()).await?;

    let mut stdout_task = child.stdout.take().map(|mut pipe| {
        AbortOnDrop::new(tokio::spawn(async move {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf).await;
            buf
        }))
    });
    let mut stderr_task = child.stderr.take().map(|mut pipe| {
        AbortOnDrop::new(tokio::spawn(async move {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf).await;
            buf
        }))
    });

    let status = {
        let cancel_fut = async {
            match cancel.as_deref_mut() {
                Some(tok) => tok.cancelled().await,
                None => std::future::pending::<()>().await,
            }
        };

        tokio::select! {
            biased;
            _ = cancel_fut => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                if let Some(task) = stdout_task.as_mut() {
                    task.abort();
                }
                if let Some(task) = stderr_task.as_mut() {
                    task.abort();
                }
                return Err(gdrive_oauth_cancelled_error());
            }
            res = child.wait() => {
                res.map_err(|e| {
                    IpcError::with_detail("RCLONE_ERROR", "Failed waiting for rclone OAuth", e.to_string())
                })?
            }
            _ = tokio::time::sleep(timeout) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                if let Some(task) = stdout_task.as_mut() {
                    task.abort();
                }
                if let Some(task) = stderr_task.as_mut() {
                    task.abort();
                }
                let msg = match active_proxy.as_deref() {
                    Some(p) => format!(
                        "Timed out waiting for Google Drive authorization via rclone (proxy: {p}). Verify the proxy can reach oauth2.googleapis.com or close any stuck rclone process on port 53682 and retry."
                    ),
                    None => "Timed out waiting for Google Drive authorization via rclone. If another rclone window is stuck on port 53682, close it and retry — or enable your system proxy / TUN if oauth2.googleapis.com requires a proxy.".to_string(),
                };
                return Err(IpcError::new("GDRIVE_OAUTH_TIMEOUT", msg));
            }
        }
    };

    // Drain stdout and stderr concurrently under a single shared deadline, aborting lingering
    // reader tasks (e.g. if a grandchild inherited stdout/stderr FDs) on timeout or cancel.
    let drain_deadline = tokio::time::Instant::now() + pipe_drain_timeout;
    let (stdout_bytes, stderr_bytes) = run_cancellable(&mut cancel, async {
        tokio::join!(
            async {
                match stdout_task.as_mut() {
                    Some(task) => task.join_until(drain_deadline).await.unwrap_or_default(),
                    None => Vec::new(),
                }
            },
            async {
                match stderr_task.as_mut() {
                    Some(task) => task.join_until(drain_deadline).await.unwrap_or_default(),
                    None => Vec::new(),
                }
            },
        )
    })
    .await?;

    if !status.success() {
        let stderr = strip_ansi_escapes(&String::from_utf8_lossy(&stderr_bytes));
        let stdout = strip_ansi_escapes(&String::from_utf8_lossy(&stdout_bytes));
        let combined = match (stderr.trim().is_empty(), stdout.trim().is_empty()) {
            (false, false) => format!("{stderr}\n{stdout}"),
            (false, true) => stderr,
            (true, false) => stdout,
            (true, true) => String::new(),
        };
        let mut detail = if combined.is_empty() {
            format!("rclone exited with status {status}")
        } else {
            huma_storage::extract_rclone_error(&combined)
        };
        if looks_like_rclone_network_failure(&detail) {
            let proxy_note = match active_proxy.as_deref() {
                Some(p) => format!(" (proxy={p})"),
                None => " (no system/env proxy detected; enable System Proxy / TUN or set HTTPS_PROXY to reach oauth2.googleapis.com)".to_string(),
            };
            detail.push_str(&proxy_note);
        }
        return Err(IpcError::with_detail(
            "GDRIVE_OAUTH_FAILED",
            "Google Drive authorization via rclone was cancelled or failed.",
            detail,
        ));
    }

    Ok(())
}

#[cfg(test)]
async fn accept_oauth_loopback_callback(
    listener: &TcpListener,
    expected_path: &str,
    timeout: Duration,
) -> IpcResult<HashMap<String, String>> {
    accept_oauth_loopback_callback_with_cancel(listener, expected_path, timeout, None).await
}

async fn accept_oauth_loopback_callback_with_cancel(
    listener: &TcpListener,
    expected_path: &str,
    timeout: Duration,
    mut cancel: Option<&mut GdriveOauthCancelToken>,
) -> IpcResult<HashMap<String, String>> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if let Some(tok) = cancel.as_deref() {
            tok.check_cancelled()?;
        }
        let accept_res = run_cancellable(
            &mut cancel,
            tokio::time::timeout_at(deadline, listener.accept()),
        )
        .await?;
        let (mut socket, _) = accept_res
            .map_err(|_| {
                IpcError::new(
                    "GDRIVE_OAUTH_TIMEOUT",
                    "Timed out waiting for Google Drive browser authorization.",
                )
            })?
            .map_err(|e| IpcError::io("Failed accepting OAuth loopback callback", e))?;

        let read_deadline = deadline.min(tokio::time::Instant::now() + Duration::from_secs(5));
        let mut req_buf = Vec::with_capacity(2048);
        let mut chunk = [0u8; 2048];
        loop {
            let read_res = match run_cancellable(
                &mut cancel,
                tokio::time::timeout_at(read_deadline, socket.read(&mut chunk)),
            )
            .await
            {
                Ok(res) => res,
                Err(err) => {
                    let _ = socket.shutdown().await;
                    return Err(err);
                }
            };
            match read_res {
                Ok(Ok(0)) => break,
                Ok(Ok(n)) => {
                    req_buf.extend_from_slice(&chunk[..n]);
                    if req_buf.windows(4).any(|w| w == b"\r\n\r\n")
                        || req_buf.windows(2).any(|w| w == b"\n\n")
                        || req_buf.len() >= 8192
                    {
                        break;
                    }
                }
                Ok(Err(_)) | Err(_) => break,
            }
        }

        if let Some(tok) = cancel.as_deref() {
            if tok.is_cancelled() {
                let _ = socket.shutdown().await;
                return Err(gdrive_oauth_cancelled_error());
            }
        }

        if req_buf.is_empty() {
            let _ = socket.shutdown().await;
            continue;
        }

        let req_text = String::from_utf8_lossy(&req_buf);
        let mut req_line_parts = req_text
            .lines()
            .next()
            .map(str::split_whitespace)
            .into_iter()
            .flatten();
        let method = req_line_parts.next();
        let target = req_line_parts.next();
        let path = target.map(|t| t.split('?').next().unwrap_or(t));

        if method != Some("GET") || path != Some(expected_path) {
            let not_found =
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            let _ = socket.write_all(not_found).await;
            let _ = socket.flush().await;
            let _ = socket.shutdown().await;
            continue;
        }

        let params = parse_oauth_callback_query(&req_text);
        let body = if params.contains_key("error") {
            "<!doctype html><html><body style=\"font-family:system-ui;padding:32px;text-align:center\"><h2>Google Drive Authorization Failed</h2><p>You can close this tab and return to Huma Desktop.</p></body></html>"
        } else {
            "<!doctype html><html><body style=\"font-family:system-ui;padding:32px;text-align:center\"><h2>Huma Connected to Google Drive</h2><p>You can close this tab and return to Huma Desktop.</p></body></html>"
        };
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = socket.write_all(response.as_bytes()).await;
        let _ = socket.flush().await;
        let _ = socket.shutdown().await;
        if let Some(tok) = cancel.as_deref() {
            tok.check_cancelled()?;
        }
        return Ok(params);
    }
}

/// Pure-Rust Cloudflare R2 mount (no `wrangler` CLI dependency!).
#[allow(clippy::too_many_arguments)]
pub async fn mount_cloudflare_oauth(
    paths: &HumaPaths,
    engine: &V2Engine,
    bucket: String,
    prefix: Option<String>,
    remote_name: Option<String>,
    passphrase: Option<String>,
    _relogin: Option<bool>,
    pull_after: Option<bool>,
    quota: Option<RemoteQuotaPolicy>,
) -> IpcResult<MountCloudflareOauthResponse> {
    let trimmed_bucket = bucket.trim();
    if trimmed_bucket.is_empty() || trimmed_bucket.starts_with('-') {
        return Err(IpcError::invalid_input("Invalid Cloudflare R2 bucket name."));
    }
    let resolved_remote = match remote_name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(r) => validate_remote_name(r)?,
        None => "origin".to_string(),
    };
    let clean_prefix = prefix
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.trim_matches('/'))
        .filter(|s| !s.is_empty());

    let r2_url = match clean_prefix {
        Some(p) => format!("r2://{trimmed_bucket}/{p}"),
        None => format!("r2://{trimmed_bucket}"),
    };

    let existing_list = list_remotes_sync(paths)?;
    let existing = existing_list
        .remotes
        .iter()
        .find(|r| r.name == resolved_remote);
    let mode = if existing.is_some() { "edit" } else { "add" };

    let remote = upsert_remote_sync(
        paths,
        UpsertRemoteInput {
            name: resolved_remote.clone(),
            mode: mode.to_string(),
            provider: "r2".to_string(),
            url: r2_url,
            set_as_default: Some(true),
            encryption_passphrase: trim_opt(passphrase),
            quota: quota.or_else(|| {
                Some(RemoteQuotaPolicy {
                    preset: Some("r2-free".to_string()),
                    ..Default::default()
                })
            }),
            ..Default::default()
        },
    )?;

    if pull_after == Some(true) {
        let _ = pull_remote(paths, engine, Some(&resolved_remote)).await;
    }

    Ok(MountCloudflareOauthResponse {
        bucket: trimmed_bucket.to_string(),
        bucket_created: false,
        authenticated_via_browser: false,
        remote,
    })
}

/// Pure-Rust Google Drive loopback OAuth2 PKCE flow (with optional `rclone` zero-form fallback).
pub async fn mount_google_drive_oauth(
    paths: &HumaPaths,
    input: MountGoogleDriveOauthInput,
) -> IpcResult<MountGoogleDriveOauthResponse> {
    let remote_name = match input
        .remote_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(r) => validate_remote_name(r)?,
        None => "origin".to_string(),
    };
    let app_data = input.app_data.unwrap_or(false);
    let raw_folder = input
        .folder
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(if app_data { "appDataFolder" } else { "HumaSync" });
    let normalized_url = if app_data && !raw_folder.starts_with("appDataFolder") {
        if raw_folder.is_empty() {
            "gdrive://appDataFolder".to_string()
        } else {
            normalize_gdrive_url(&format!("appDataFolder/{raw_folder}"))?
        }
    } else {
        normalize_gdrive_url(raw_folder)?
    };
    let display_folder = normalized_url
        .strip_prefix("gdrive://")
        .unwrap_or(raw_folder)
        .to_string();

    let runtime_default_cid = std::env::var("HUMA_DEFAULT_GDRIVE_CLIENT_ID").ok();
    let runtime_default_csec = std::env::var("HUMA_DEFAULT_GDRIVE_CLIENT_SECRET").ok();
    let client_id = trim_opt(input.client_id)
        .or_else(|| std::env::var("HUMA_GDRIVE_CLIENT_ID").ok())
        .or_else(|| {
            resolve_default_gdrive_client_id(
                runtime_default_cid.as_deref(),
                option_env!("HUMA_DEFAULT_GDRIVE_CLIENT_ID"),
            )
        });
    let client_secret = trim_and_validate_secret_opt(input.client_secret, "clientSecret")?
        .or_else(|| std::env::var("HUMA_GDRIVE_CLIENT_SECRET").ok())
        .or_else(|| {
            resolve_default_gdrive_client_secret(
                runtime_default_csec.as_deref(),
                option_env!("HUMA_DEFAULT_GDRIVE_CLIENT_SECRET"),
            )
        });
    let validated_passphrase = trim_and_validate_secret_opt(input.passphrase, "passphrase")?;

    let existing_list = list_remotes_sync(paths)?;
    let mode = if existing_list.remotes.iter().any(|r| r.name == remote_name) {
        "edit"
    } else {
        "add"
    };

    let mut oauth_guard = GdriveOauthAttemptGuard::begin().await;
    oauth_guard.check_cancelled()?;

    let Some(cid) = client_id else {
        // Optional rclone fallback if installed (zero `huma` CLI!)
        if let Some(rclone_bin) = find_binary_in_path("rclone", None) {
            run_rclone_gdrive_oauth_with_cancel(
                &rclone_bin,
                "huma-gdrive",
                app_data,
                Duration::from_secs(GOOGLE_DRIVE_OAUTH_TIMEOUT_SECS),
                Some(oauth_guard.cancel_token_mut()),
                None,
            )
            .await?;
            oauth_guard.check_cancelled()?;
            let rclone_url = format!("rclone://huma-gdrive/{display_folder}");
            let quota_policy = if input.apply_free_tier_cap == Some(true) {
                Some(RemoteQuotaPolicy {
                    preset: Some("gdrive-free".to_string()),
                    ..Default::default()
                })
            } else {
                Some(RemoteQuotaPolicy {
                    preset: Some("unlimited".to_string()),
                    ..Default::default()
                })
            };
            let remote = upsert_remote_sync(
                paths,
                UpsertRemoteInput {
                    name: remote_name,
                    mode: mode.to_string(),
                    provider: "rclone".to_string(),
                    url: rclone_url,
                    set_as_default: Some(true),
                    encryption_passphrase: validated_passphrase,
                    quota: quota_policy,
                    ..Default::default()
                },
            )?;
            return Ok(MountGoogleDriveOauthResponse {
                message: format!("Mounted Google Drive via rclone at {}", remote.url),
                remote,
                folder: display_folder,
                account_email: None,
                authenticated_via_browser: true,
            });
        }

        return Err(IpcError::new(
            "GDRIVE_OAUTH_CONFIG_REQUIRED",
            "Google Drive OAuth Client ID is not configured in this build. Expand Advanced OAuth Settings to supply a Client ID, or install `rclone`.",
        ));
    };

    run_native_pkce_gdrive_oauth(
        paths,
        NativePkceGdriveOauthParams {
            remote_name,
            mode: mode.to_string(),
            normalized_url,
            display_folder,
            app_data,
            client_id: cid,
            client_secret,
            validated_passphrase,
            apply_free_tier_cap: input.apply_free_tier_cap,
            timeout: Duration::from_secs(GOOGLE_DRIVE_OAUTH_TIMEOUT_SECS),
            token_endpoint: "https://oauth2.googleapis.com/token".to_string(),
            about_endpoint: "https://www.googleapis.com/drive/v3/about?fields=user(emailAddress)"
                .to_string(),
        },
        &mut oauth_guard,
        open_browser_url,
    )
    .await
}

struct NativePkceGdriveOauthParams {
    remote_name: String,
    mode: String,
    normalized_url: String,
    display_folder: String,
    app_data: bool,
    client_id: String,
    client_secret: Option<String>,
    validated_passphrase: Option<String>,
    apply_free_tier_cap: Option<bool>,
    timeout: Duration,
    token_endpoint: String,
    about_endpoint: String,
}

async fn run_native_pkce_gdrive_oauth<F>(
    paths: &HumaPaths,
    cfg: NativePkceGdriveOauthParams,
    oauth_guard: &mut GdriveOauthAttemptGuard,
    open_browser: F,
) -> IpcResult<MountGoogleDriveOauthResponse>
where
    F: FnOnce(&str) -> IpcResult<()>,
{
    oauth_guard.check_cancelled()?;

    // Native Pure-Rust Loopback OAuth2 PKCE Flow
    let listener = TcpListener::bind("127.0.0.1:0").await.map_err(|e| {
        IpcError::io("Failed to bind loopback OAuth callback listener", e)
    })?;
    let port = listener
        .local_addr()
        .map_err(|e| IpcError::io("Failed reading loopback OAuth listener port", e))?
        .port();
    let redirect_uri = format!("http://127.0.0.1:{port}/oauth2callback");

    let verifier = generate_pkce_verifier();
    let challenge = compute_pkce_challenge(&verifier);
    let state_token = generate_pkce_verifier();
    let scope = if cfg.app_data {
        "https://www.googleapis.com/auth/drive.appdata https://www.googleapis.com/auth/userinfo.email"
    } else {
        "https://www.googleapis.com/auth/drive.file https://www.googleapis.com/auth/drive.metadata.readonly https://www.googleapis.com/auth/userinfo.email"
    };

    let mut auth_url = Url::parse("https://accounts.google.com/o/oauth2/v2/auth")
        .map_err(|e| IpcError::internal(format!("Failed constructing Google OAuth URL: {e}")))?;
    auth_url
        .query_pairs_mut()
        .append_pair("client_id", &cfg.client_id)
        .append_pair("redirect_uri", &redirect_uri)
        .append_pair("response_type", "code")
        .append_pair("scope", scope)
        .append_pair("access_type", "offline")
        .append_pair("prompt", "consent")
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("state", &state_token);

    // Re-check right before opening a browser tab so a pre-cancelled attempt never opens one.
    oauth_guard.check_cancelled()?;
    open_browser(auth_url.as_str())?;

    let params = accept_oauth_loopback_callback_with_cancel(
        &listener,
        "/oauth2callback",
        cfg.timeout,
        Some(oauth_guard.cancel_token_mut()),
    )
    .await?;

    if let Some(err) = params.get("error") {
        return Err(IpcError::new(
            "GDRIVE_OAUTH_DENIED",
            format!("Google Drive authorization failed: {err}"),
        ));
    }
    if params.get("state").map(String::as_str) != Some(state_token.as_str()) {
        return Err(IpcError::new(
            "GDRIVE_OAUTH_STATE_MISMATCH",
            "Google Drive OAuth state verification failed.",
        ));
    }
    let code = params.get("code").cloned().ok_or_else(|| {
        IpcError::new(
            "GDRIVE_OAUTH_NO_CODE",
            "Google Drive OAuth callback did not contain an authorization code.",
        )
    })?;

    oauth_guard.check_cancelled()?;

    let http = huma_storage::proxy::apply_proxy_to_reqwest_builder(
        reqwest::Client::builder().timeout(Duration::from_secs(30)),
        None,
        true,
    )
    .build()
    .map_err(|e| IpcError::internal(format!("Failed building HTTP client: {e}")))?;

    let mut form = vec![
        ("code", code),
        ("client_id", cfg.client_id.clone()),
        ("redirect_uri", redirect_uri),
        ("grant_type", "authorization_code".to_string()),
        ("code_verifier", verifier),
    ];
    if let Some(ref sec) = cfg.client_secret {
        form.push(("client_secret", sec.clone()));
    }

    let (access_token, refresh_token, account_email) = {
        let mut cancel_opt = Some(oauth_guard.cancel_token_mut());
        let token_resp = run_cancellable(
            &mut cancel_opt,
            http.post(&cfg.token_endpoint).form(&form).send(),
        )
        .await?
        .map_err(|e| {
            IpcError::with_detail("GDRIVE_OAUTH_ERROR", "Token exchange failed", e.to_string())
        })?;

        if !token_resp.status().is_success() {
            let status = token_resp.status().as_u16();
            let body = run_cancellable(&mut cancel_opt, token_resp.text())
                .await?
                .unwrap_or_default();
            return Err(IpcError::with_detail(
                "GDRIVE_OAUTH_ERROR",
                format!("Google OAuth token exchange failed (HTTP {status})"),
                body,
            ));
        }

        let token_json: Value = run_cancellable(&mut cancel_opt, token_resp.json())
            .await?
            .map_err(|e| {
                IpcError::with_detail("PARSE_ERROR", "Invalid OAuth token JSON", e.to_string())
            })?;
        let access_token = token_json
            .get("access_token")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let refresh_token = token_json
            .get("refresh_token")
            .and_then(Value::as_str)
            .map(ToString::to_string);

        // Fetch account email best-effort while staying immediately cancellable.
        let account_email = if let Some(ref at) = access_token {
            match run_cancellable(
                &mut cancel_opt,
                http.get(&cfg.about_endpoint)
                    .bearer_auth(at)
                    .timeout(Duration::from_secs(10))
                    .send(),
            )
            .await?
            {
                Ok(resp) if resp.status().is_success() => {
                    run_cancellable(&mut cancel_opt, resp.json::<Value>())
                        .await?
                        .ok()
                        .and_then(|v| {
                            v.get("user")
                                .and_then(|u| u.get("emailAddress"))
                                .and_then(Value::as_str)
                                .map(ToString::to_string)
                        })
                }
                _ => None,
            }
        } else {
            None
        };

        (access_token, refresh_token, account_email)
    };

    // Re-check before persisting config/credentials so a late cancel never writes a remote.
    oauth_guard.check_cancelled()?;

    let quota_policy = if cfg.apply_free_tier_cap == Some(true) {
        Some(RemoteQuotaPolicy {
            preset: Some("gdrive-free".to_string()),
            ..Default::default()
        })
    } else {
        Some(RemoteQuotaPolicy {
            preset: Some("unlimited".to_string()),
            ..Default::default()
        })
    };

    let remote = upsert_remote_sync(
        paths,
        UpsertRemoteInput {
            name: cfg.remote_name,
            mode: cfg.mode,
            provider: "gdrive".to_string(),
            url: cfg.normalized_url,
            set_as_default: Some(true),
            client_id: Some(cfg.client_id),
            client_secret: cfg.client_secret,
            refresh_token,
            access_token,
            account_email: account_email.clone(),
            encryption_passphrase: cfg.validated_passphrase,
            quota: quota_policy,
            ..Default::default()
        },
    )?;

    let message = match account_email.as_deref() {
        Some(email) => format!("Mounted Google Drive ({email}) at {}", remote.url),
        None => format!("Mounted Google Drive at {}", remote.url),
    };

    Ok(MountGoogleDriveOauthResponse {
        remote,
        folder: cfg.display_folder,
        account_email,
        authenticated_via_browser: true,
        message,
    })
}

// ---------------------------------------------------------------------------
// Remote Quota Policy, Live Provider Probing (30 TB / Unlimited GDrive) & Maintenance
// ---------------------------------------------------------------------------

pub fn validate_and_normalize_quota_policy(
    policy: &RemoteQuotaPolicy,
) -> IpcResult<RemoteQuotaPolicy> {
    let preset = match policy.preset.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some("r2-free") => Some("r2-free".to_string()),
        Some("gdrive-free") => Some("gdrive-free".to_string()),
        Some("custom") => Some("custom".to_string()),
        Some("unlimited") => Some("unlimited".to_string()),
        Some(other) => {
            return Err(IpcError::invalid_input(format!(
                "Invalid quota preset \"{other}\". Expected \"r2-free\", \"gdrive-free\", \"custom\", or \"unlimited\"."
            )));
        }
        None => None,
    };

    if let Some(max_bytes) = policy.max_bytes {
        if max_bytes == 0 {
            return Err(IpcError::invalid_input("maxBytes must be greater than 0."));
        }
    }

    if let Some(warn_percent) = policy.warn_percent {
        if !(10..=99).contains(&warn_percent) {
            return Err(IpcError::invalid_input(
                "warnPercent must be between 10 and 99.",
            ));
        }
    }

    let on_exceed = match policy
        .on_exceed
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some("rotate") => Some("rotate".to_string()),
        Some("block") => Some("block".to_string()),
        Some("warn") => Some("warn".to_string()),
        Some(other) => {
            return Err(IpcError::invalid_input(format!(
                "Invalid onExceed policy \"{other}\". Expected \"rotate\", \"block\", or \"warn\"."
            )));
        }
        None => None,
    };

    let rotate = if let Some(ref rot) = policy.rotate {
        if let Some(keep) = rot.keep_recent_bundles {
            if !(1..=50).contains(&keep) {
                return Err(IpcError::invalid_input(
                    "keepRecentBundles must be between 1 and 50.",
                ));
            }
        }
        if let Some(target) = rot.target_percent {
            if !(20..=95).contains(&target) {
                return Err(IpcError::invalid_input(
                    "targetPercent must be between 20 and 95.",
                ));
            }
        }
        if let Some(days) = rot.max_age_days {
            if !(1..=3650).contains(&days) {
                return Err(IpcError::invalid_input(
                    "maxAgeDays must be between 1 and 3650.",
                ));
            }
        }
        Some(rot.clone())
    } else {
        None
    };

    let mut normalized = RemoteQuotaPolicy {
        preset: preset.clone(),
        max_bytes: policy.max_bytes,
        warn_percent: policy.warn_percent,
        on_exceed,
        rotate,
    };

    match preset.as_deref() {
        Some("r2-free") => {
            if normalized.max_bytes.is_none() {
                normalized.max_bytes = Some(CLOUDFLARE_R2_SAFE_CAP_BYTES);
            }
            if normalized.warn_percent.is_none() {
                normalized.warn_percent = Some(80);
            }
            if normalized.on_exceed.is_none() {
                normalized.on_exceed = Some("rotate".to_string());
            }
            let rot = normalized.rotate.get_or_insert_with(RemoteRotatePolicy::default);
            rot.compact_bundles.get_or_insert(true);
            rot.keep_recent_bundles.get_or_insert(2);
            rot.prune_orphan_blobs.get_or_insert(true);
            rot.evict_oldest_blobs.get_or_insert(false);
            rot.target_percent.get_or_insert(80);
        }
        Some("gdrive-free") => {
            if normalized.max_bytes.is_none() {
                normalized.max_bytes = Some(GOOGLE_DRIVE_SAFE_CAP_BYTES);
            }
            if normalized.warn_percent.is_none() {
                normalized.warn_percent = Some(80);
            }
            if normalized.on_exceed.is_none() {
                normalized.on_exceed = Some("rotate".to_string());
            }
            let rot = normalized.rotate.get_or_insert_with(RemoteRotatePolicy::default);
            rot.compact_bundles.get_or_insert(true);
            rot.keep_recent_bundles.get_or_insert(2);
            rot.prune_orphan_blobs.get_or_insert(true);
            rot.evict_oldest_blobs.get_or_insert(false);
            rot.target_percent.get_or_insert(80);
        }
        Some("unlimited") => {
            normalized.max_bytes = None;
        }
        _ => {}
    }

    Ok(normalized)
}

pub fn set_remote_quota_sync(
    paths: &HumaPaths,
    remote_name: &str,
    policy: &RemoteQuotaPolicy,
) -> IpcResult<RemoteQuotaPolicy> {
    if !paths.config_path.is_file() {
        return Err(IpcError::not_initialized(&paths.home.to_string_lossy()));
    }
    let valid_name = validate_remote_name(remote_name)?;
    let normalized = validate_and_normalize_quota_policy(policy)?;

    let mut root = read_json_object(&paths.config_path)?;
    let remotes_map = root
        .get_mut("remotes")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| {
            IpcError::not_found(format!("Remote \"{valid_name}\" is not configured."))
        })?;
    let remote_obj = remotes_map
        .get_mut(&valid_name)
        .and_then(Value::as_object_mut)
        .ok_or_else(|| {
            IpcError::not_found(format!("Remote \"{valid_name}\" is not configured."))
        })?;

    let now = now_iso_string();
    remote_obj.insert("quota".to_string(), serde_json::to_value(&normalized)?);
    remote_obj.insert("updatedAt".to_string(), Value::String(now.clone()));
    root.insert("updatedAt".to_string(), Value::String(now));

    write_json_atomic(&paths.config_path, &Value::Object(root), 0o644)?;
    invalidate_quota_cache(paths, &valid_name);
    Ok(normalized)
}

/// Live Pure-Rust remote quota measurement with persistent 10-minute disk cache
/// (`~/.huma/v2/quota-cache.json`). Pass `force_refresh = true` to bypass cache and probe live.
pub async fn get_remote_quota(
    paths: &HumaPaths,
    remote_name: Option<String>,
) -> IpcResult<RemoteQuotaReport> {
    get_remote_quota_with_options(paths, remote_name, false).await
}

/// Probes remote storage quota, returning a cached entry from `~/.huma/v2/quota-cache.json`
/// in 0 ms (ZERO `rclone`/network calls) when `force_refresh == false`, the URL matches, and
/// age `< 10 minutes`.
pub async fn get_remote_quota_with_options(
    paths: &HumaPaths,
    remote_name: Option<String>,
    force_refresh: bool,
) -> IpcResult<RemoteQuotaReport> {
    let spec = resolve_remote_spec(paths, remote_name.as_deref())?;
    if !force_refresh {
        if let Some(cached) = load_valid_cached_quota(paths, &spec.name, &spec.url, Utc::now()) {
            return Ok(cached);
        }
    }

    let policy = spec.quota_policy.clone().unwrap_or_default();

    if spec.kind == "huma-server" {
        let now_iso = now_iso_string();
        let report = RemoteQuotaReport {
            remote_name: spec.name.clone(),
            remote_url: spec.url.clone(),
            kind: spec.kind,
            supported: true,
            reason: Some("Managed by Huma Enterprise Server".to_string()),
            measured_at: now_iso.clone(),
            manifest_generation: 0,
            total_used_bytes: 0,
            bundles_bytes: 0,
            bundle_count: 0,
            active_bundles_bytes: 0,
            superseded_bundles_bytes: 0,
            superseded_bundle_count: 0,
            blobs_bytes: 0,
            blob_count: 0,
            referenced_blobs_bytes: 0,
            orphan_blobs_bytes: 0,
            orphan_blob_count: 0,
            manifest_bytes: 0,
            reclaimable_bytes: 0,
            active_ref_count: 0,
            oldest_blob_at: None,
            newest_bundle_at: None,
            free_tier: None,
            provider_total_bytes: None,
            provider_used_bytes: None,
            provider_free_bytes: None,
            provider_unlimited: Some(true),
            provider_quota: None,
            policy,
            cap_usage_percent: None,
            over_warning: false,
            over_cap: false,
            unfetched_refs: Vec::new(),
            packs_bytes: Some(0),
            chunks_bytes: Some(0),
            wals_bytes: Some(0),
            epochs_bytes: Some(0),
            wal_count: Some(0),
            epoch_count: Some(0),
            packfiles_bytes: Some(0),
            packfile_count: Some(0),
            cached_at: Some(now_iso.clone()),
            from_cache: Some(false),
        };
        store_cached_quota(paths, &spec.name, &spec.url, &now_iso, &report);
        return Ok(report);
    }

    let store = create_object_store(&spec.config, &spec.credentials).map_err(map_storage_err)?;
    let objects = store.list_prefix("v2/").await.map_err(map_storage_err)?;
    let live_provider_quota = store.storage_quota().await.ok().flatten();

    let breakdown = summarize_remote_storage(&objects);
    let total_used_bytes = breakdown.total_used_bytes;
    let content_bytes = breakdown
        .packs_bytes
        .saturating_add(breakdown.chunks_bytes)
        .saturating_add(breakdown.packfiles_bytes);
    let content_count = breakdown
        .pack_count
        .saturating_add(breakdown.chunk_count)
        .saturating_add(breakdown.packfile_count);
    let is_gdrive = spec.kind == "gdrive"
        || (spec.kind == "rclone" && is_rclone_gdrive_url(&spec.url));
    let is_r2 = spec.kind == "cf-r2"
        || (spec.kind == "s3"
            && (spec.url.starts_with("r2://") || spec.config.account_id.is_some()));

    let storage_preset = match policy.preset.as_deref() {
        Some("r2-free") => Some(StorageQuotaPreset::R2Free),
        Some("gdrive-free") => Some(StorageQuotaPreset::GdriveFree),
        Some("custom") => Some(StorageQuotaPreset::Custom),
        Some("unlimited") => Some(StorageQuotaPreset::Unlimited),
        _ => None,
    };

    let effective_storage_policy = if is_gdrive {
        resolve_gdrive_quota_policy(storage_preset, policy.max_bytes, live_provider_quota.as_ref())
    } else {
        StorageQuotaPolicy {
            preset: storage_preset.unwrap_or(if is_r2 {
                StorageQuotaPreset::R2Free
            } else {
                StorageQuotaPreset::Unlimited
            }),
            max_bytes: policy.max_bytes.or(if is_r2 {
                Some(CLOUDFLARE_R2_SAFE_CAP_BYTES)
            } else {
                None
            }),
            warn_percent: policy.warn_percent.unwrap_or(80).clamp(10, 99) as u8,
            on_exceed: match policy.on_exceed.as_deref() {
                Some("block") => StorageQuotaExceedAction::Block,
                Some("rotate") => StorageQuotaExceedAction::PromptGc,
                _ => StorageQuotaExceedAction::Warn,
            },
        }
    };

    let eval = evaluate_quota(
        total_used_bytes,
        &effective_storage_policy,
        live_provider_quota.as_ref(),
    );

    let free_tier = if is_r2 {
        Some(RemoteFreeTierInfo {
            provider: "cloudflare-r2".to_string(),
            storage_limit_bytes: CLOUDFLARE_R2_FREE_STORAGE_BYTES,
            safe_recommended_cap_bytes: CLOUDFLARE_R2_SAFE_CAP_BYTES,
            class_a_limit_monthly: Some(CLOUDFLARE_R2_FREE_CLASS_A_OPS),
            class_b_limit_monthly: Some(CLOUDFLARE_R2_FREE_CLASS_B_OPS),
            usage_percent: ((total_used_bytes as f64 / CLOUDFLARE_R2_FREE_STORAGE_BYTES as f64)
                * 10_000.0)
                .round()
                / 100.0,
        })
    } else if is_gdrive
        && live_provider_quota
            .as_ref()
            .is_some_and(|pq| !is_gdrive_paid_or_unlimited(pq))
    {
        Some(RemoteFreeTierInfo {
            provider: "google-drive".to_string(),
            storage_limit_bytes: GOOGLE_DRIVE_FREE_STORAGE_BYTES,
            safe_recommended_cap_bytes: GOOGLE_DRIVE_SAFE_CAP_BYTES,
            class_a_limit_monthly: None,
            class_b_limit_monthly: None,
            usage_percent: ((total_used_bytes as f64 / GOOGLE_DRIVE_FREE_STORAGE_BYTES as f64)
                * 10_000.0)
                .round()
                / 100.0,
        })
    } else {
        None
    };

    let provider_quota_dto = live_provider_quota.as_ref().map(|pq| DesktopProviderStorageQuota {
        provider: if is_gdrive {
            "google-drive".to_string()
        } else {
            spec.kind.clone()
        },
        total_bytes: pq.total_bytes,
        used_bytes: pq.used_bytes,
        free_bytes: pq.free_bytes,
        trashed_bytes: pq.trashed_bytes,
        unlimited: Some(pq.unlimited),
        source: Some(pq.source.clone()),
    });

    let now_iso = now_iso_string();
    let report = RemoteQuotaReport {
        remote_name: spec.name.clone(),
        remote_url: spec.url.clone(),
        kind: spec.kind,
        supported: true,
        reason: None,
        measured_at: now_iso.clone(),
        manifest_generation: breakdown.epoch_count,
        total_used_bytes,
        bundles_bytes: breakdown.wals_bytes.saturating_add(breakdown.epochs_bytes),
        bundle_count: breakdown.wal_count.saturating_add(breakdown.epoch_count),
        active_bundles_bytes: breakdown.epochs_bytes,
        superseded_bundles_bytes: breakdown.wals_bytes,
        superseded_bundle_count: breakdown.wal_count,
        blobs_bytes: content_bytes,
        blob_count: content_count,
        referenced_blobs_bytes: content_bytes,
        orphan_blobs_bytes: 0,
        orphan_blob_count: 0,
        manifest_bytes: breakdown.manifest_bytes,
        reclaimable_bytes: breakdown.wals_bytes,
        active_ref_count: breakdown.wal_count.min(1) + breakdown.epoch_count.min(1),
        oldest_blob_at: breakdown.oldest_object_at,
        newest_bundle_at: breakdown.newest_object_at,
        free_tier,
        provider_total_bytes: live_provider_quota.as_ref().and_then(|p| p.total_bytes),
        provider_used_bytes: live_provider_quota.as_ref().and_then(|p| p.used_bytes),
        provider_free_bytes: live_provider_quota.as_ref().and_then(|p| p.free_bytes),
        provider_unlimited: live_provider_quota.as_ref().map(|p| p.unlimited),
        provider_quota: provider_quota_dto,
        policy,
        cap_usage_percent: eval.usage_percent,
        over_warning: eval.over_warning,
        over_cap: eval.over_cap,
        unfetched_refs: Vec::new(),
        packs_bytes: Some(breakdown.packs_bytes),
        chunks_bytes: Some(breakdown.chunks_bytes),
        wals_bytes: Some(breakdown.wals_bytes),
        epochs_bytes: Some(breakdown.epochs_bytes),
        wal_count: Some(breakdown.wal_count),
        epoch_count: Some(breakdown.epoch_count),
        packfiles_bytes: Some(breakdown.packfiles_bytes),
        packfile_count: Some(breakdown.packfile_count),
        cached_at: Some(now_iso.clone()),
        from_cache: Some(false),
    };
    store_cached_quota(paths, &spec.name, &spec.url, &now_iso, &report);
    Ok(report)
}

/// Legacy `rotate_remote` compatibility wrapper delegating cleanly to explicit v2 `compact_remote`
/// and `gc_remote` (zero CLI!).
#[allow(clippy::too_many_arguments)]
pub async fn rotate_remote(
    paths: &HumaPaths,
    remote_name: Option<String>,
    dry_run: Option<bool>,
    compact_bundles: Option<bool>,
    prune_orphans: Option<bool>,
    _evict_oldest_blobs: Option<bool>,
    max_age_days: Option<u64>,
    _keep_bundles: Option<u64>,
    _target_percent: Option<u64>,
) -> IpcResult<RemoteRotateResult> {
    let is_dry_run = dry_run.unwrap_or(false);
    let before = get_remote_quota(paths, remote_name.clone()).await?;
    let target_name = before.remote_name.clone();

    if before.kind == "huma-server" {
        return Err(IpcError::with_detail(
            "SERVER_MANAGED",
            format!(
                "Remote \"{target_name}\" is a Mode B huma-server endpoint; huma-server manages catalog compaction and garbage collection server-side."
            ),
            "Client-side compaction and GC only apply to Mode A object-storage remotes.",
        ));
    }

    let compacted_key = if compact_bundles.unwrap_or(true) {
        compact_remote(paths, Some(&target_name), is_dry_run, 1)
            .await
            .ok()
            .and_then(|r| r.epoch_id)
    } else {
        None
    };

    let gc_res = if prune_orphans.unwrap_or(true) {
        gc_remote(
            paths,
            Some(&target_name),
            is_dry_run,
            max_age_days.unwrap_or(7).min(3650) as u32,
            true,
            true,
        )
        .await?
    } else {
        GcRemoteResult {
            dry_run: is_dry_run,
            wals_deleted: 0,
            chunks_deleted: 0,
            bytes_reclaimed: 0,
            skipped_within_grace: 0,
        }
    };

    let quota_after =
        get_remote_quota_with_options(paths, Some(target_name.clone()), !is_dry_run).await?;
    let freed_bytes = gc_res.bytes_reclaimed;
    let after_bytes = if is_dry_run {
        before.total_used_bytes.saturating_sub(freed_bytes)
    } else {
        quota_after.total_used_bytes
    };

    Ok(RemoteRotateResult {
        remote_name: target_name,
        dry_run: is_dry_run,
        before_bytes: before.total_used_bytes,
        after_bytes,
        freed_bytes,
        compacted_bundle_key: compacted_key,
        bundles_removed: gc_res.wals_deleted as u64,
        bundles_freed_bytes: 0,
        orphan_blobs_removed: gc_res.chunks_deleted as u64,
        orphan_blobs_freed_bytes: freed_bytes,
        evicted_blobs_removed: 0,
        evicted_blobs_freed_bytes: 0,
        skipped_unfetched_refs: Vec::new(),
        quota_after,
    })
}

/// Helper converting `PullReport` / `PushReport` / `BidirectionalSyncReport` into the
/// backward-compatible `StorageSyncResult` / `BidirectionalSyncResult` JSON shapes.
pub fn pull_report_to_json(remote: &str, report: &PullReport) -> Value {
    json!({
        "remote": remote,
        "branch": "v2",
        "updated": report.events_pulled > 0,
        "pulled": report.events_pulled > 0,
        "pushed": false,
        "diverged": false,
        "alreadyInProgress": false,
        "eventsPulled": report.events_pulled,
        "turnsIndexed": report.turns_indexed,
        "snapshotsIndexed": report.snapshots_indexed,
        "headsAdvanced": report.heads_advanced,
        "packsDownloaded": report.packs_downloaded,
        "chunksDownloaded": report.chunks_downloaded,
        "message": format!(
            "Pulled {} events ({} turns, {} snapshots) from {}",
            report.events_pulled, report.turns_indexed, report.snapshots_indexed, remote
        ),
    })
}

pub fn push_report_to_json(remote: &str, report: &PushReport) -> Value {
    json!({
        "remote": remote,
        "branch": "v2",
        "updated": report.events_pushed > 0,
        "pushed": report.events_pushed > 0,
        "pulled": false,
        "diverged": false,
        "eventsPushed": report.events_pushed,
        "packsUploaded": report.packs_uploaded,
        "chunksUploaded": report.chunks_uploaded,
        "message": format!(
            "Pushed {} events ({} packs, {} chunks) to {}",
            report.events_pushed, report.packs_uploaded, report.chunks_uploaded, remote
        ),
    })
}

pub fn bidirectional_report_to_json(remote: &str, report: &BidirectionalSyncReport) -> Value {
    json!({
        "remote": remote,
        "branch": "v2",
        "pulled": report.pull.events_pulled > 0,
        "pushed": report.push.events_pushed > 0,
        "diverged": false,
        "alreadyInProgress": false,
        "eventsPulled": report.pull.events_pulled,
        "turnsIndexed": report.pull.turns_indexed,
        "snapshotsIndexed": report.pull.snapshots_indexed,
        "headsAdvanced": report.pull.heads_advanced,
        "eventsPushed": report.push.events_pushed,
        "packsUploaded": report.push.packs_uploaded,
        "chunksUploaded": report.push.chunks_uploaded,
        "message": format!(
            "Synced with {} (pulled {} events, pushed {} events)",
            remote, report.pull.events_pulled, report.push.events_pushed
        ),
    })
}

pub fn already_in_progress_sync_json(remote: &str) -> Value {
    json!({
        "remote": remote,
        "branch": "v2",
        "pulled": false,
        "pushed": false,
        "diverged": false,
        "alreadyInProgress": true,
        "message": format!("Sync is already in progress for {remote}"),
        "localSnapshot": Value::Null,
    })
}

#[cfg(test)]
mod mode_b_vault_sync_tests {
    use super::*;
    use axum::body::Bytes;
    use axum::extract::{Path as AxumPath, Query, State};
    use axum::http::{header, HeaderMap, StatusCode};
    use axum::response::IntoResponse;
    use axum::routing::get;
    use axum::Router;
    use huma_adapters::AdapterEnv;
    use huma_core::crypto::envelope::has_humaenc2_magic;
    use huma_core::dlp::DefaultDlpScanner;
    use huma_core::fingerprint::ProjectIdentity;
    use huma_core::ids::{HarnessId, ProjectId};
    use huma_core::ingest::{
        hydrate_head_snapshot, ingest_exported_session, IngestArtifact, IngestRequest, IngestTurn,
    };
    use huma_core::model::{
        ArtifactKind, ProjectKind, SnapshotKind, TurnRole, TurnStatus, TurnType,
    };
    use huma_core::traits::DlpPolicy;
    use huma_server::{
        build_router, PresignSigner, Role, S3PresignConfig, ServerState, SqliteCatalogStore,
    };
    use huma_storage::mode_b::mode_b_org_key_scope;
    use std::net::SocketAddr;
    use std::sync::RwLock;
    use tempfile::TempDir;

    #[derive(Clone, Default)]
    struct MockS3 {
        objects: Arc<RwLock<HashMap<String, Vec<u8>>>>,
    }

    async fn s3_put(
        State(state): State<MockS3>,
        AxumPath(key): AxumPath<String>,
        Query(query): Query<HashMap<String, String>>,
        headers: HeaderMap,
        body: Bytes,
    ) -> impl IntoResponse {
        if headers.contains_key(header::AUTHORIZATION) {
            return (StatusCode::FORBIDDEN, "unexpected bearer token on S3 PUT").into_response();
        }
        if query.get("X-Amz-Algorithm").map(String::as_str) != Some("AWS4-HMAC-SHA256") {
            return (StatusCode::FORBIDDEN, "missing SigV4 algorithm").into_response();
        }
        state
            .objects
            .write()
            .expect("mock s3 write lock")
            .insert(key, body.to_vec());
        (StatusCode::OK, [(header::ETAG, "\"etag\"")]).into_response()
    }

    async fn s3_get(
        State(state): State<MockS3>,
        AxumPath(key): AxumPath<String>,
        Query(query): Query<HashMap<String, String>>,
        headers: HeaderMap,
    ) -> impl IntoResponse {
        if headers.contains_key(header::AUTHORIZATION) {
            return (StatusCode::FORBIDDEN, "unexpected bearer token on S3 GET").into_response();
        }
        if query.get("X-Amz-Algorithm").map(String::as_str) != Some("AWS4-HMAC-SHA256") {
            return (StatusCode::FORBIDDEN, "missing SigV4 algorithm").into_response();
        }
        let found = state
            .objects
            .read()
            .expect("mock s3 read lock")
            .get(&key)
            .cloned();
        match found {
            Some(bytes) => (StatusCode::OK, bytes).into_response(),
            None => (StatusCode::NOT_FOUND, "NoSuchKey").into_response(),
        }
    }

    fn make_deterministic_bytes(len: usize, seed: u64) -> Vec<u8> {
        let mut buf = vec![0u8; len];
        let mut st = seed ^ 0x9e37_79b9_7f4a_7c15u64;
        for chunk in buf.chunks_mut(8) {
            st ^= st << 13;
            st ^= st >> 7;
            st ^= st << 17;
            let b = st.to_le_bytes();
            let n = chunk.len();
            chunk.copy_from_slice(&b[..n]);
        }
        buf
    }

    #[tokio::test]
    async fn two_device_desktop_mode_b_e2ee_passphrase_sync_across_different_remote_names() {
        let srv_tmp = TempDir::new().expect("server tempdir");
        let s3 = MockS3::default();
        let s3_router = Router::new()
            .route("/*key", get(s3_get).put(s3_put))
            .with_state(s3.clone());
        let s3_listener = TcpListener::bind("127.0.0.1:0".parse::<SocketAddr>().unwrap())
            .await
            .unwrap();
        let s3_addr = s3_listener.local_addr().unwrap();
        let _s3_task = tokio::spawn(async move {
            let _ = axum::serve(s3_listener, s3_router).await;
        });

        let store = Arc::new(
            SqliteCatalogStore::open(srv_tmp.path().join("catalog.db"), 4, 64).unwrap(),
        );
        let presigner = PresignSigner::new(S3PresignConfig {
            bucket: "huma-desktop-2dev-e2ee".to_string(),
            region: "us-east-1".to_string(),
            endpoint: Some(format!("http://{s3_addr}")),
            prefix: "desktop-zk".to_string(),
            path_style: true,
            access_key_id: "AKIAIOSFODNN7EXAMPLE".to_string(),
            secret_access_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".to_string(),
            session_token: None,
            default_ttl_secs: 900,
        })
        .unwrap();
        let state = ServerState::new(store, presigner, "desktop-zk".to_string(), 256);
        let router = build_router(state.clone());
        let srv_listener = TcpListener::bind("127.0.0.1:0".parse::<SocketAddr>().unwrap())
            .await
            .unwrap();
        let srv_addr = srv_listener.local_addr().unwrap();
        let server_url = format!("http://{srv_addr}");
        let _srv_task = tokio::spawn(async move {
            let _ = axum::serve(srv_listener, router).await;
        });

        let org = OrgId::new("acme-desktop-2dev").unwrap();
        let proj_id = ProjectId::new("git-desk2dev00000001").unwrap();
        let shared_passphrase = "ultra-secret-shared-passphrase-2dev";

        state
            .seed_principal(
                "tok-dev-a",
                "alice-desktop",
                org.clone(),
                vec![Role::ProjectWriter],
                vec![(proj_id.to_string(), Role::ProjectWriter)],
            )
            .await
            .unwrap();
        state
            .seed_principal(
                "tok-dev-b",
                "bob-desktop",
                org.clone(),
                vec![Role::ProjectReader],
                vec![(proj_id.to_string(), Role::ProjectReader)],
            )
            .await
            .unwrap();

        // Create Device A (remote name "corp-a") and Device B (remote name "corp-b", empty DB & CAS)
        let dev_tmp = TempDir::new().expect("devices tempdir");
        let home_a = dev_tmp.path().join("device-a");
        let home_b = dev_tmp.path().join("device-b");
        fs::create_dir_all(&home_a).unwrap();
        fs::create_dir_all(&home_b).unwrap();

        let paths_a = HumaPaths::from_home(home_a.join(".huma"));
        let engine_a = Arc::new(V2Engine::with_adapter_env(
            paths_a.clone(),
            AdapterEnv::with_home(&home_a).with_macos(true),
        ));
        engine_a
            .init_huma(None, Some("macbook-a"), Some("Alice Mac"))
            .await
            .unwrap();

        let paths_b = HumaPaths::from_home(home_b.join(".huma"));
        let engine_b = Arc::new(V2Engine::with_adapter_env(
            paths_b.clone(),
            AdapterEnv::with_home(&home_b).with_macos(true),
        ));
        engine_b
            .init_huma(None, Some("studio-b"), Some("Bob Studio"))
            .await
            .unwrap();

        upsert_remote(
            &paths_a,
            UpsertRemoteInput {
                name: "corp-a".to_string(),
                mode: "add".to_string(),
                provider: "huma-server".to_string(),
                url: server_url.clone(),
                bearer_token: Some("tok-dev-a".to_string()),
                hydration_mode: Some("on-demand".to_string()),
                enc_tier: Some("e2ee-passphrase".to_string()),
                encryption_passphrase: Some(shared_passphrase.to_string()),
                set_as_default: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        upsert_remote(
            &paths_b,
            UpsertRemoteInput {
                name: "corp-b".to_string(),
                mode: "add".to_string(),
                provider: "huma-server".to_string(),
                url: server_url.clone(),
                bearer_token: Some("tok-dev-b".to_string()),
                hydration_mode: Some("on-demand".to_string()),
                enc_tier: Some("e2ee-passphrase".to_string()),
                encryption_passphrase: Some(shared_passphrase.to_string()),
                set_as_default: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        // Device A ingests a session with turns + multi-chunk 1.25 MiB native mirror
        let secret_marker = "DESKTOP_TWO_DEVICE_E2EE_SECRET_CANARY_5522";
        let mirror_bytes = make_deterministic_bytes(1280 * 1024, 0x1234_5678_9ABC_DEF0);
        let (db_a, cas_a, clock_a) = engine_a.open_store().unwrap();
        let ingested = ingest_exported_session(
            &IngestRequest {
                org_id: org.clone(),
                device_id: engine_a.resolve_device_id(),
                harness: HarnessId::ClaudeCode,
                conversation_id: Some("conv-desk-2dev-01".to_string()),
                title: "Desktop 2-Device Passphrase Sync".to_string(),
                project_identity_override: Some(ProjectIdentity {
                    project_id: proj_id.clone(),
                    name: "desktop-2dev-zk".to_string(),
                    kind: ProjectKind::Git,
                    root_path: None,
                    git_root_commit: Some("5555555555555555555555555555555555555555".to_string()),
                    git_remote_url: Some("github.com/acme/desktop-2dev-zk".to_string()),
                    raw_git_remote_url: None,
                    code_commit_sha: None,
                    code_branch: None,
                }),
                created_at: "2026-12-03T13:40:00Z".to_string(),
                updated_at: "2026-12-03T13:41:00Z".to_string(),
                turns: vec![IngestTurn {
                    step_index: Some(0),
                    role: TurnRole::User,
                    turn_type: TurnType::Message,
                    content: format!("End-to-end encrypted across devices: {secret_marker}"),
                    thinking: None,
                    tool_calls: Vec::new(),
                    model: Some("claude-sonnet-4".to_string()),
                    status: TurnStatus::Completed,
                    usage: None,
                    code_provenance: None,
                    created_at: "2026-12-03T13:40:10Z".to_string(),
                    metadata: None,
                }],
                artifacts: vec![IngestArtifact {
                    relative_path: "native/session.sqlite".to_string(),
                    artifact_kind: ArtifactKind::NativeMirror,
                    bytes: mirror_bytes.clone(),
                    mime_type: Some("application/x-sqlite3".to_string()),
                }],
                snapshot_kind: SnapshotKind::HeadLatest,
                ..Default::default()
            },
            &db_a,
            cas_a.as_ref(),
            &clock_a,
            &DefaultDlpScanner::new(),
            &DlpPolicy::enterprise_default(),
        )
        .unwrap();

        // Device A pushes via remote "corp-a"
        let (rname_a, push_rep) = push_remote(&paths_a, &engine_a, Some("corp-a"))
            .await
            .expect("Device A push_remote");
        assert_eq!(rname_a, "corp-a");
        assert!(push_rep.events_pushed >= 3);

        // Verify ALL blobs in Mock S3 are HUMAENC2 ciphertext with zero plaintext leakage!
        let stored_objs = s3.objects.read().unwrap().clone();
        assert!(stored_objs.len() >= 3);
        for (k, bytes) in &stored_objs {
            assert!(
                has_humaenc2_magic(bytes),
                "S3 blob '{k}' MUST be HUMAENC2 encrypted"
            );
            assert!(
                !String::from_utf8_lossy(bytes).contains(secret_marker),
                "S3 blob '{k}' MUST NOT contain plaintext"
            );
        }

        // Verify Device B starts completely empty (zero sessions, zero vault_keys!)
        let (db_b, cas_b, _) = engine_b.open_store().unwrap();
        assert!(db_b.list_vault_keys().unwrap().is_empty());
        assert!(db_b.get_session(ingested.session_id).unwrap().is_none());

        // Device B pulls via DIFFERENT remote name "corp-b" sharing ONLY the passphrase!
        let (rname_b, pull_rep) = pull_remote(&paths_b, &engine_b, Some("corp-b"))
            .await
            .expect("Device B pull_remote must decrypt Device A's HUMAENC2 .hpack");
        assert_eq!(rname_b, "corp-b");
        assert_eq!(pull_rep.events_pulled, push_rep.events_pushed);
        assert_eq!(pull_rep.turns_indexed, 1);

        // Verify Device B decrypted and indexed session + turns locally
        let sess_b = db_b
            .get_session(ingested.session_id)
            .unwrap()
            .expect("session must exist on Device B");
        assert_eq!(sess_b.title, "Desktop 2-Device Passphrase Sync");
        let hits_b = db_b.search_sessions_and_turns(secret_marker, 10).unwrap();
        assert_eq!(hits_b.turns.len(), 1);

        // Verify both devices converged on the EXACT SAME canonical org VaultKeyMeta (never remote_name!)
        let keys_a = db_a.list_vault_keys().unwrap();
        let keys_b = db_b.list_vault_keys().unwrap();
        assert_eq!(keys_a.len(), 1);
        assert_eq!(keys_a, keys_b);
        assert_eq!(keys_a[0].scope, mode_b_org_key_scope(org.as_str()));

        // Device B hydrates native mirror .hchk chunks and decrypts bit-for-bit!
        let hyd_b = engine_b
            .hydrate_head(
                &ingested.session_id.to_string(),
                ingested.head_id.as_str(),
                Some("corp-b"),
            )
            .await
            .expect("Device B hydrate_head must decrypt Device A's HUMAENC2 .hchk blobs");
        assert!(hyd_b.chunks_downloaded >= 2);
        assert!(hyd_b.hydrated);

        let mat_b =
            hydrate_head_snapshot(&db_b, cas_b.as_ref(), ingested.session_id, &ingested.head_id)
                .unwrap();
        assert_eq!(mat_b.artifacts.len(), 1);
        assert_eq!(
            mat_b.artifacts[0].bytes, mirror_bytes,
            "Device B hydrated & decrypted mirror bytes MUST match Device A bit-for-bit!"
        );
    }
}

#[cfg(test)]
mod oauth_mount_tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::time::Instant;
    use tokio::net::TcpStream;
    use tokio::sync::Notify;

    static ACTIVE_OAUTH_TEST_LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();

    async fn lock_active_oauth_test() -> tokio::sync::MutexGuard<'static, ()> {
        ACTIVE_OAUTH_TEST_LOCK
            .get_or_init(|| tokio::sync::Mutex::new(()))
            .lock()
            .await
    }

    #[cfg(unix)]
    fn write_fake_executable(path: &Path, content: &str) {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;

        let mut tmp_os = path.as_os_str().to_os_string();
        tmp_os.push(".tmp");
        let tmp_path = PathBuf::from(tmp_os);
        {
            let mut file = fs::File::create(&tmp_path).unwrap();
            file.write_all(content.as_bytes()).unwrap();
            file.sync_all().unwrap();
        }
        let mut perms = fs::metadata(&tmp_path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&tmp_path, perms).unwrap();
        fs::rename(&tmp_path, path).unwrap();
    }

    fn init_temp_huma_paths() -> (tempfile::TempDir, HumaPaths) {
        let dir = tempfile::tempdir().unwrap();
        let paths = HumaPaths::from_home(dir.path().join(".huma"));
        fs::create_dir_all(&paths.home).unwrap();
        fs::write(&paths.config_path, r#"{"version":2,"remotes":{}}"#).unwrap();
        (dir, paths)
    }

    #[tokio::test]
    async fn accept_oauth_loopback_callback_survives_preconnect_and_favicon() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let client = tokio::spawn(async move {
            // 1. Speculative 0-byte browser preconnect socket that closes immediately.
            let preconnect = TcpStream::connect(addr).await.unwrap();
            drop(preconnect);

            // 2. Browser `/favicon.ico` probe must get a clean 404 and NOT abort the callback loop.
            let mut fav = TcpStream::connect(addr).await.unwrap();
            fav.write_all(b"GET /favicon.ico HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
                .await
                .unwrap();
            let mut fav_resp = String::new();
            fav.read_to_string(&mut fav_resp).await.unwrap();
            assert!(
                fav_resp.starts_with("HTTP/1.1 404 Not Found\r\n"),
                "expected 404 for /favicon.ico, got: {fav_resp}"
            );
            assert!(fav_resp.contains("Content-Length: 0\r\n"));

            // 3. Actual OAuth redirect callback must receive 200 OK with Content-Length & HTML.
            let mut cb = TcpStream::connect(addr).await.unwrap();
            cb.write_all(
                b"GET /oauth2callback?code=abc123&state=xyz HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
            )
            .await
            .unwrap();
            let mut cb_resp = String::new();
            cb.read_to_string(&mut cb_resp).await.unwrap();
            assert!(
                cb_resp.starts_with("HTTP/1.1 200 OK\r\n"),
                "expected 200 OK for callback, got: {cb_resp}"
            );
            assert!(cb_resp.contains("Content-Length: "));
            assert!(cb_resp.contains("Connection: close\r\n"));
            assert!(cb_resp.contains("Huma Connected to Google Drive"));
        });

        let params =
            accept_oauth_loopback_callback(&listener, "/oauth2callback", Duration::from_secs(5))
                .await
                .expect("callback should succeed after preconnect + favicon");
        client.await.unwrap();

        assert_eq!(params.get("code").map(String::as_str), Some("abc123"));
        assert_eq!(params.get("state").map(String::as_str), Some("xyz"));
    }

    #[tokio::test]
    async fn accept_oauth_loopback_callback_handles_error_param_and_timeout() {
        // 1. Error query parameter returns error HTML page and surfaces params cleanly.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let client = tokio::spawn(async move {
            let mut cb = TcpStream::connect(addr).await.unwrap();
            cb.write_all(
                b"GET /oauth2callback?error=access_denied&state=s1 HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
            )
            .await
            .unwrap();
            let mut resp = String::new();
            cb.read_to_string(&mut resp).await.unwrap();
            assert!(resp.starts_with("HTTP/1.1 200 OK\r\n"));
            assert!(resp.contains("Content-Length: "));
            assert!(resp.contains("Google Drive Authorization Failed"));
        });

        let params =
            accept_oauth_loopback_callback(&listener, "/oauth2callback", Duration::from_secs(5))
                .await
                .unwrap();
        client.await.unwrap();
        assert_eq!(
            params.get("error").map(String::as_str),
            Some("access_denied")
        );

        // 2. Timeout when no matching callback arrives.
        let timeout_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let err = accept_oauth_loopback_callback(
            &timeout_listener,
            "/oauth2callback",
            Duration::from_millis(120),
        )
        .await
        .unwrap_err();
        assert_eq!(err.code, "GDRIVE_OAUTH_TIMEOUT");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_rclone_gdrive_oauth_uses_noninteractive_args_closed_stdin_and_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let args_log = dir.path().join("args.log");
        let env_log = dir.path().join("env.log");

        // 1. Happy path: records argv & NO_COLOR, verifies stdin is closed (read returns EOF
        //    immediately without hanging).
        let ok_bin = dir.path().join("fake-rclone-ok");
        let ok_script = format!(
            r#"#!/bin/sh
set -eu
printf '%s\n' "$*" >> '{args}'
printf 'NO_COLOR=%s\n' "${{NO_COLOR:-}}" >> '{env}'
# If stdin were inherited/open to a pipe/TTY, this read would block; with Stdio::null() it gets immediate EOF.
if IFS= read -r _line; then
  echo "unexpected stdin input" >&2
  exit 2
fi
exit 0
"#,
            args = args_log.display(),
            env = env_log.display()
        );
        write_fake_executable(&ok_bin, &ok_script);

        let started = Instant::now();
        run_rclone_gdrive_oauth(&ok_bin, "huma-gdrive", false, Duration::from_secs(5))
            .await
            .expect("drive.file rclone oauth should succeed");
        run_rclone_gdrive_oauth(&ok_bin, "huma-gdrive-app", true, Duration::from_secs(5))
            .await
            .expect("drive.appfolder rclone oauth should succeed");
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "closed stdin must return immediately without hanging"
        );

        let logged_args: Vec<String> = fs::read_to_string(&args_log)
            .unwrap()
            .lines()
            .map(ToString::to_string)
            .collect();
        assert_eq!(
            logged_args,
            vec![
                "config create huma-gdrive drive scope=drive.file config_is_local=true config_change_team_drive=false team_drive=",
                "config create huma-gdrive-app drive scope=drive.appfolder config_is_local=true config_change_team_drive=false team_drive=",
            ]
        );
        let logged_env = fs::read_to_string(&env_log).unwrap();
        assert!(logged_env.contains("NO_COLOR=1"));

        // 2. Non-zero exit surfaces sanitized stderr/stdout snippet (stripping NOTICE banners).
        let fail_bin = dir.path().join("fake-rclone-fail");
        let fail_script = r#"#!/bin/sh
cat >&2 <<'EOF'
2026/12/04 12:00:00 NOTICE: Config file "/tmp/rclone.conf" not found - using defaults
2026/12/04 12:00:01 ERROR : Failed to configure token: listen tcp 127.0.0.1:53682: bind: address already in use
EOF
exit 1
"#;
        write_fake_executable(&fail_bin, fail_script);

        let fail_err =
            run_rclone_gdrive_oauth(&fail_bin, "huma-gdrive", false, Duration::from_secs(5))
                .await
                .unwrap_err();
        assert_eq!(fail_err.code, "GDRIVE_OAUTH_FAILED");
        let detail = fail_err.detail.as_deref().unwrap_or_default();
        assert!(
            detail.contains("address already in use"),
            "expected root cause in detail, got: {detail}"
        );
        assert!(
            !detail.contains("NOTICE:"),
            "NOTICE banner should be stripped from detail, got: {detail}"
        );

        // 3. Hung rclone child is cleanly killed on timeout and returns GDRIVE_OAUTH_TIMEOUT.
        let hang_bin = dir.path().join("fake-rclone-hang");
        write_fake_executable(&hang_bin, "#!/bin/sh\nexec sleep 30\n");

        let hang_started = Instant::now();
        let timeout_err = run_rclone_gdrive_oauth(
            &hang_bin,
            "huma-gdrive",
            false,
            Duration::from_millis(200),
        )
        .await
        .unwrap_err();
        assert_eq!(timeout_err.code, "GDRIVE_OAUTH_TIMEOUT");
        assert!(
            timeout_err.message.contains("53682"),
            "timeout message should mention port 53682 hint, got: {}",
            timeout_err.message
        );
        assert!(
            hang_started.elapsed() < Duration::from_secs(5),
            "kill_on_drop must terminate hung rclone promptly, elapsed={:?}",
            hang_started.elapsed()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_rclone_gdrive_oauth_injects_proxy_env_cancels_cleanly_and_reports_network_hints() {
        let _slot_lock = lock_active_oauth_test().await;
        let dir = tempfile::tempdir().unwrap();
        let env_log = dir.path().join("proxy-env.log");

        // 1. Proxy env propagation: explicit socks5h:// proxy is normalized to Go-compatible
        //    socks5:// across HTTPS_PROXY/HTTP_PROXY/ALL_PROXY, NO_PROXY bypasses loopback,
        //    and RCLONE_CONTIMEOUT is set.
        let proxy_bin = dir.path().join("fake-rclone-proxy");
        let proxy_script = format!(
            r#"#!/bin/sh
set -eu
cat > '{env}' <<EOF
HTTPS_PROXY=${{HTTPS_PROXY:-}}
https_proxy=${{https_proxy:-}}
HTTP_PROXY=${{HTTP_PROXY:-}}
ALL_PROXY=${{ALL_PROXY:-}}
NO_PROXY=${{NO_PROXY:-}}
RCLONE_CONTIMEOUT=${{RCLONE_CONTIMEOUT:-}}
EOF
exit 0
"#,
            env = env_log.display()
        );
        write_fake_executable(&proxy_bin, &proxy_script);

        run_rclone_gdrive_oauth_with_cancel(
            &proxy_bin,
            "huma-gdrive",
            false,
            Duration::from_secs(5),
            None,
            Some("socks5h://127.0.0.1:7890"),
        )
        .await
        .expect("fake rclone with proxy should succeed");

        let logged = fs::read_to_string(&env_log).unwrap();
        assert!(logged.contains("HTTPS_PROXY=socks5://127.0.0.1:7890"));
        assert!(logged.contains("https_proxy=socks5://127.0.0.1:7890"));
        assert!(logged.contains("HTTP_PROXY=socks5://127.0.0.1:7890"));
        assert!(logged.contains("ALL_PROXY=socks5://127.0.0.1:7890"));
        assert!(logged.contains("NO_PROXY=127.0.0.1,localhost,::1"));
        assert!(logged.contains("RCLONE_CONTIMEOUT="));

        // 2. Network timeout errors include proxy diagnostic context.
        let net_fail_bin = dir.path().join("fake-rclone-net-fail");
        write_fake_executable(
            &net_fail_bin,
            "#!/bin/sh\necho '2026/12/05 09:57:08 ERROR : Failed to configure token: Post \"https://oauth2.googleapis.com/token\": dial tcp 74.125.142.95:443: i/o timeout' >&2\nexit 1\n",
        );

        let net_err = run_rclone_gdrive_oauth_with_cancel(
            &net_fail_bin,
            "huma-gdrive",
            false,
            Duration::from_secs(5),
            None,
            Some("http://127.0.0.1:7890"),
        )
        .await
        .unwrap_err();
        assert_eq!(net_err.code, "GDRIVE_OAUTH_FAILED");
        let detail = net_err.detail.as_deref().unwrap_or_default();
        assert!(detail.contains("i/o timeout"), "got: {detail}");
        assert!(
            detail.contains("proxy=http://127.0.0.1:7890"),
            "network failure should surface active proxy diagnostic, got: {detail}"
        );

        // 3. Single-flight guard + cancel_google_drive_oauth immediately kills hung rclone child.
        let hang_bin = dir.path().join("fake-rclone-cancel");
        write_fake_executable(&hang_bin, "#!/bin/sh\nexec sleep 30\n");

        let started = Instant::now();
        let first_bin = hang_bin.clone();
        let first_task = tokio::spawn(async move {
            let mut guard = GdriveOauthAttemptGuard::begin().await;
            run_rclone_gdrive_oauth_with_cancel(
                &first_bin,
                "huma-gdrive",
                false,
                Duration::from_secs(30),
                Some(guard.cancel_token_mut()),
                None,
            )
            .await
        });

        // Give the first task a moment to claim the active slot and spawn `sleep 30`.
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert!(
            cancel_google_drive_oauth().await,
            "canceling an in-flight OAuth attempt must return true"
        );
        let cancel_err = first_task.await.unwrap().unwrap_err();
        assert_eq!(cancel_err.code, "GDRIVE_OAUTH_CANCELLED");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "cancellation must terminate hung rclone promptly, elapsed={:?}",
            started.elapsed()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn rclone_oauth_redacts_proxy_credentials_and_reports_go_normalized_proxy() {
        let dir = tempfile::tempdir().unwrap();
        let env_log = dir.path().join("cred-env.log");

        // 1. Network failure: subprocess receives real auth URL (normalized to socks5://), while
        //    user-facing error redacts credentials and reports Go-normalized `socks5://`.
        let net_fail_bin = dir.path().join("fake-rclone-cred-fail");
        let net_fail_script = format!(
            r#"#!/bin/sh
printf 'HTTPS_PROXY=%s\n' "${{HTTPS_PROXY:-}}" > '{env}'
echo '2026/12/05 09:57:08 ERROR : Failed to configure token: Post "https://oauth2.googleapis.com/token": dial tcp 74.125.142.95:443: i/o timeout' >&2
exit 1
"#,
            env = env_log.display()
        );
        write_fake_executable(&net_fail_bin, &net_fail_script);

        let err = run_rclone_gdrive_oauth_with_cancel(
            &net_fail_bin,
            "huma-gdrive",
            false,
            Duration::from_secs(5),
            None,
            Some("socks5h://alice:supersecret@127.0.0.1:1080"),
        )
        .await
        .unwrap_err();
        assert_eq!(err.code, "GDRIVE_OAUTH_FAILED");
        let logged = fs::read_to_string(&env_log).unwrap();
        assert!(
            logged.contains("HTTPS_PROXY=socks5://alice:supersecret@127.0.0.1:1080"),
            "rclone subprocess must still receive full proxy credentials, got: {logged}"
        );
        let detail = err.detail.as_deref().unwrap_or_default();
        assert!(
            detail.contains("proxy=socks5://127.0.0.1:1080"),
            "diagnostic should report Go-normalized redacted proxy, got: {detail}"
        );
        assert!(!detail.contains("alice"), "username leaked: {detail}");
        assert!(!detail.contains("supersecret"), "password leaked: {detail}");
        assert!(
            !detail.contains("socks5h://"),
            "unnormalized socks5h:// scheme leaked: {detail}"
        );

        // 2. Timeout error also redacts proxy credentials and reports Go-normalized URL.
        let hang_bin = dir.path().join("fake-rclone-cred-timeout");
        write_fake_executable(&hang_bin, "#!/bin/sh\nexec sleep 30\n");

        let timeout_err = run_rclone_gdrive_oauth_with_cancel(
            &hang_bin,
            "huma-gdrive",
            false,
            Duration::from_millis(150),
            None,
            Some("socks5h://bob:topsecret@127.0.0.1:1080"),
        )
        .await
        .unwrap_err();
        assert_eq!(timeout_err.code, "GDRIVE_OAUTH_TIMEOUT");
        assert!(
            timeout_err.message.contains("(proxy: socks5://127.0.0.1:1080)"),
            "timeout message should include Go-normalized redacted proxy, got: {}",
            timeout_err.message
        );
        assert!(
            !timeout_err.message.contains("bob") && !timeout_err.message.contains("topsecret"),
            "credentials leaked into timeout message: {}",
            timeout_err.message
        );
    }

    #[tokio::test]
    async fn abort_on_drop_and_rclone_pipe_drain_abort_lingering_tasks() {
        struct DropFlag(Arc<AtomicBool>);
        impl Drop for DropFlag {
            fn drop(&mut self) {
                self.0.store(true, AtomicOrdering::SeqCst);
            }
        }

        // 1. Dropping AbortOnDrop aborts its spawned reader task promptly.
        let dropped_on_drop = Arc::new(AtomicBool::new(false));
        let flag1 = Arc::clone(&dropped_on_drop);
        let guard1 = AbortOnDrop::new(tokio::spawn(async move {
            let _flag = DropFlag(flag1);
            std::future::pending::<Vec<u8>>().await
        }));
        tokio::task::yield_now().await;
        drop(guard1);
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert!(
            dropped_on_drop.load(AtomicOrdering::SeqCst),
            "AbortOnDrop::drop must abort detached pipe task"
        );

        // 2. join_until timeout aborts its spawned reader task promptly.
        let dropped_on_timeout = Arc::new(AtomicBool::new(false));
        let flag2 = Arc::clone(&dropped_on_timeout);
        let mut guard2 = AbortOnDrop::new(tokio::spawn(async move {
            let _flag = DropFlag(flag2);
            std::future::pending::<Vec<u8>>().await
        }));
        tokio::task::yield_now().await;
        let joined = guard2
            .join_until(tokio::time::Instant::now() + Duration::from_millis(50))
            .await;
        assert!(joined.is_none());
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert!(
            dropped_on_timeout.load(AtomicOrdering::SeqCst),
            "AbortOnDrop::join_until must abort task on timeout"
        );

        // 3. On Unix, if a grandchild inherits both stdout & stderr FDs after rclone exits,
        //    draining stdout & stderr runs concurrently under ONE shared deadline (not 2x).
        #[cfg(unix)]
        {
            let dir = tempfile::tempdir().unwrap();
            let pid_file = dir.path().join("grandchild.pid");
            let bin = dir.path().join("fake-rclone-grandchild-fd");
            let script = format!(
                "#!/bin/sh\nsleep 15 &\necho $! > '{}'\nexit 0\n",
                pid_file.display()
            );
            write_fake_executable(&bin, &script);

            let started = Instant::now();
            run_rclone_gdrive_oauth_inner(
                &bin,
                "huma-gdrive",
                false,
                Duration::from_secs(5),
                Duration::from_millis(800),
                None,
                Some("http://127.0.0.1:7890"),
            )
            .await
            .expect("exit 0 should succeed even when grandchild inherits FDs");
            let elapsed = started.elapsed();

            // Clean up the background `sleep 15` grandchild before asserting timing.
            if let Ok(pid_raw) = fs::read_to_string(&pid_file) {
                let pid = pid_raw.trim();
                if !pid.is_empty() {
                    let _ = std::process::Command::new("kill").arg("-9").arg(pid).status();
                }
            }

            assert!(
                elapsed < Duration::from_millis(1450),
                "stdout/stderr drain must be concurrent under one 800ms deadline (sequential would take >=1600ms), elapsed={elapsed:?}"
            );
        }
    }

    #[tokio::test]
    async fn accept_oauth_loopback_callback_cancels_promptly_during_idle_socket_read() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (cancel_tx, mut cancel_token) = GdriveOauthCancelToken::new();

        // Keep an idle preconnect TCP socket open without sending any bytes (simulating a 5s
        // browser speculative preconnect).
        let _idle_socket = TcpStream::connect(addr).await.unwrap();

        let started = Instant::now();
        let canceller = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(80)).await;
            let _ = cancel_tx.send(true);
        });

        let err = accept_oauth_loopback_callback_with_cancel(
            &listener,
            "/oauth2callback",
            Duration::from_secs(10),
            Some(&mut cancel_token),
        )
        .await
        .unwrap_err();
        canceller.await.unwrap();

        assert_eq!(err.code, "GDRIVE_OAUTH_CANCELLED");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "cancel during idle socket.read must not wait 5s read timeout, elapsed={:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn pre_cancelled_oauth_attempt_never_spawns_rclone_or_opens_browser() {
        let _slot_lock = lock_active_oauth_test().await;

        // 1. Pre-cancel during GdriveOauthAttemptGuard::begin() wait: rclone must NEVER be spawned.
        #[cfg(unix)]
        {
            let dir = tempfile::tempdir().unwrap();
            let spawned_flag = dir.path().join("rclone-spawned.flag");
            let marker_bin = dir.path().join("fake-rclone-marker");
            let script = format!("#!/bin/sh\ntouch '{}'\nexit 0\n", spawned_flag.display());
            write_fake_executable(&marker_bin, &script);

            let first_ready = Arc::new(Notify::new());
            let first_ready_tx = Arc::clone(&first_ready);
            let attempt1 = tokio::spawn(async move {
                let mut guard = GdriveOauthAttemptGuard::begin().await;
                first_ready_tx.notify_one();
                guard.cancel_token_mut().cancelled().await;
                // Hold the slot briefly during teardown so attempt 2 waits inside begin().
                tokio::time::sleep(Duration::from_millis(160)).await;
            });
            first_ready.notified().await;

            let bin_for_second = marker_bin.clone();
            let attempt2 = tokio::spawn(async move {
                let mut guard = GdriveOauthAttemptGuard::begin().await;
                guard.check_cancelled()?;
                run_rclone_gdrive_oauth_with_cancel(
                    &bin_for_second,
                    "huma-gdrive",
                    false,
                    Duration::from_secs(5),
                    Some(guard.cancel_token_mut()),
                    None,
                )
                .await
            });

            // Cancel attempt 2 while it is still blocked in begin() waiting on attempt 1.
            tokio::time::sleep(Duration::from_millis(40)).await;
            assert!(cancel_google_drive_oauth().await);

            attempt1.await.unwrap();
            let err2 = attempt2.await.unwrap().unwrap_err();
            assert_eq!(err2.code, "GDRIVE_OAUTH_CANCELLED");
            assert!(
                !spawned_flag.exists(),
                "pre-cancelled rclone attempt must never spawn rclone"
            );
        }

        // 2. Pre-cancel during GdriveOauthAttemptGuard::begin() wait on native PKCE path:
        //    open_browser must NEVER be called and no remote may be persisted.
        let (_tmp, paths) = init_temp_huma_paths();
        let browser_opened = Arc::new(AtomicBool::new(false));

        let first_ready = Arc::new(Notify::new());
        let first_ready_tx = Arc::clone(&first_ready);
        let attempt1 = tokio::spawn(async move {
            let mut guard = GdriveOauthAttemptGuard::begin().await;
            first_ready_tx.notify_one();
            guard.cancel_token_mut().cancelled().await;
            tokio::time::sleep(Duration::from_millis(160)).await;
        });
        first_ready.notified().await;

        let paths_for_second = paths.clone();
        let browser_flag = Arc::clone(&browser_opened);
        let attempt2 = tokio::spawn(async move {
            let mut guard = GdriveOauthAttemptGuard::begin().await;
            run_native_pkce_gdrive_oauth(
                &paths_for_second,
                NativePkceGdriveOauthParams {
                    remote_name: "gdrive-precancel".to_string(),
                    mode: "add".to_string(),
                    normalized_url: "gdrive://HumaSync".to_string(),
                    display_folder: "HumaSync".to_string(),
                    app_data: false,
                    client_id: "test-client-id".to_string(),
                    client_secret: None,
                    validated_passphrase: None,
                    apply_free_tier_cap: None,
                    timeout: Duration::from_secs(5),
                    token_endpoint: "http://127.0.0.1:1/token".to_string(),
                    about_endpoint: "http://127.0.0.1:1/about".to_string(),
                },
                &mut guard,
                move |_url| {
                    browser_flag.store(true, AtomicOrdering::SeqCst);
                    Ok(())
                },
            )
            .await
        });

        tokio::time::sleep(Duration::from_millis(40)).await;
        assert!(cancel_google_drive_oauth().await);

        attempt1.await.unwrap();
        let err2 = attempt2.await.unwrap().unwrap_err();
        assert_eq!(err2.code, "GDRIVE_OAUTH_CANCELLED");
        assert!(
            !browser_opened.load(AtomicOrdering::SeqCst),
            "pre-cancelled PKCE attempt must never call open_browser"
        );
        assert!(list_remotes_sync(&paths).unwrap().remotes.is_empty());
    }

    #[tokio::test]
    async fn native_pkce_oauth_cancels_during_token_exchange_and_about_without_persisting() {
        let _slot_lock = lock_active_oauth_test().await;

        fn simulate_browser_callback(auth_url: &str) -> IpcResult<()> {
            let parsed = Url::parse(auth_url).unwrap();
            let mut redirect_uri = String::new();
            let mut state = String::new();
            for (k, v) in parsed.query_pairs() {
                if k == "redirect_uri" {
                    redirect_uri = v.into_owned();
                } else if k == "state" {
                    state = v.into_owned();
                }
            }
            let cb_url = Url::parse(&redirect_uri).unwrap();
            let port = cb_url.port().unwrap();
            let path = cb_url.path().to_string();
            tokio::spawn(async move {
                let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
                let req = format!(
                    "GET {path}?code=test-auth-code&state={state} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n"
                );
                let _ = stream.write_all(req.as_bytes()).await;
                let mut sink = Vec::new();
                let _ = stream.read_to_end(&mut sink).await;
            });
            Ok(())
        }

        // 1. Cancel while token endpoint hangs (would otherwise block 30s and persist on late reply).
        let (_tmp1, paths1) = init_temp_huma_paths();
        let token_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let token_addr = token_listener.local_addr().unwrap();
        let token_hit = Arc::new(Notify::new());
        let token_hit_tx = Arc::clone(&token_hit);
        let token_server = tokio::spawn(async move {
            let (mut sock, _) = token_listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let _ = sock.read(&mut buf).await;
            token_hit_tx.notify_one();
            // Stall deliberately without replying.
            tokio::time::sleep(Duration::from_secs(30)).await;
        });

        let paths1_clone = paths1.clone();
        let pkce_task1 = tokio::spawn(async move {
            let mut guard = GdriveOauthAttemptGuard::begin().await;
            run_native_pkce_gdrive_oauth(
                &paths1_clone,
                NativePkceGdriveOauthParams {
                    remote_name: "gdrive-token-cancel".to_string(),
                    mode: "add".to_string(),
                    normalized_url: "gdrive://HumaSync".to_string(),
                    display_folder: "HumaSync".to_string(),
                    app_data: false,
                    client_id: "test-client-id".to_string(),
                    client_secret: None,
                    validated_passphrase: None,
                    apply_free_tier_cap: None,
                    timeout: Duration::from_secs(10),
                    token_endpoint: format!("http://{token_addr}/token"),
                    about_endpoint: format!("http://{token_addr}/about"),
                },
                &mut guard,
                simulate_browser_callback,
            )
            .await
        });

        tokio::time::timeout(Duration::from_secs(3), token_hit.notified())
            .await
            .expect("mock token endpoint should receive POST");
        let cancel_started = Instant::now();
        assert!(cancel_google_drive_oauth().await);
        let err1 = pkce_task1.await.unwrap().unwrap_err();
        token_server.abort();

        assert_eq!(err1.code, "GDRIVE_OAUTH_CANCELLED");
        assert!(
            cancel_started.elapsed() < Duration::from_secs(2),
            "cancel during token exchange must return promptly before 3s/30s timeouts, elapsed={:?}",
            cancel_started.elapsed()
        );
        assert!(
            list_remotes_sync(&paths1).unwrap().remotes.is_empty(),
            "cancelled PKCE token exchange must not persist remote"
        );

        // 2. Cancel while `drive/v3/about` hangs (after token exchange succeeds).
        let (_tmp2, paths2) = init_temp_huma_paths();
        let token_ok_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let token_ok_addr = token_ok_listener.local_addr().unwrap();
        let token_ok_server = tokio::spawn(async move {
            let (mut sock, _) = token_ok_listener.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let _ = sock.read(&mut buf).await;
            let body = r#"{"access_token":"at-123","refresh_token":"rt-456"}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.shutdown().await;
        });

        let about_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let about_addr = about_listener.local_addr().unwrap();
        let about_hit = Arc::new(Notify::new());
        let about_hit_tx = Arc::clone(&about_hit);
        let about_server = tokio::spawn(async move {
            let (mut sock, _) = about_listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let _ = sock.read(&mut buf).await;
            about_hit_tx.notify_one();
            tokio::time::sleep(Duration::from_secs(30)).await;
        });

        let paths2_clone = paths2.clone();
        let pkce_task2 = tokio::spawn(async move {
            let mut guard = GdriveOauthAttemptGuard::begin().await;
            run_native_pkce_gdrive_oauth(
                &paths2_clone,
                NativePkceGdriveOauthParams {
                    remote_name: "gdrive-about-cancel".to_string(),
                    mode: "add".to_string(),
                    normalized_url: "gdrive://HumaSync".to_string(),
                    display_folder: "HumaSync".to_string(),
                    app_data: false,
                    client_id: "test-client-id".to_string(),
                    client_secret: None,
                    validated_passphrase: None,
                    apply_free_tier_cap: None,
                    timeout: Duration::from_secs(10),
                    token_endpoint: format!("http://{token_ok_addr}/token"),
                    about_endpoint: format!("http://{about_addr}/about"),
                },
                &mut guard,
                simulate_browser_callback,
            )
            .await
        });

        tokio::time::timeout(Duration::from_secs(3), about_hit.notified())
            .await
            .expect("mock about endpoint should receive GET");
        let cancel2_started = Instant::now();
        assert!(cancel_google_drive_oauth().await);
        let err2 = pkce_task2.await.unwrap().unwrap_err();
        token_ok_server.abort();
        about_server.abort();

        assert_eq!(err2.code, "GDRIVE_OAUTH_CANCELLED");
        assert!(
            cancel2_started.elapsed() < Duration::from_secs(2),
            "cancel during drive/v3/about must return promptly before 3s/10s timeouts, elapsed={:?}",
            cancel2_started.elapsed()
        );
        assert!(
            list_remotes_sync(&paths2).unwrap().remotes.is_empty(),
            "cancelled PKCE about fetch must not persist remote"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn quit_app_oauth_cleanup_cancels_in_flight_rclone_attempt() {
        let _slot_lock = lock_active_oauth_test().await;
        let dir = tempfile::tempdir().unwrap();
        let hang_bin = dir.path().join("fake-rclone-quit-cleanup");
        write_fake_executable(&hang_bin, "#!/bin/sh\nexec sleep 30\n");

        let started = Instant::now();
        let bin_clone = hang_bin.clone();
        let task = tokio::spawn(async move {
            let mut guard = GdriveOauthAttemptGuard::begin().await;
            run_rclone_gdrive_oauth_with_cancel(
                &bin_clone,
                "huma-gdrive",
                false,
                Duration::from_secs(30),
                Some(guard.cancel_token_mut()),
                None,
            )
            .await
        });

        tokio::time::sleep(Duration::from_millis(120)).await;
        assert!(
            crate::cancel_in_flight_oauth_on_quit().await,
            "QuitApp cleanup hook must cancel active OAuth attempt"
        );
        assert!(
            !crate::cancel_in_flight_oauth_on_quit().await,
            "subsequent QuitApp cleanup call must be a no-op returning false"
        );

        let err = task.await.unwrap().unwrap_err();
        assert_eq!(err.code, "GDRIVE_OAUTH_CANCELLED");
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "QuitApp cleanup must kill hung rclone promptly, elapsed={:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn spawn_rclone_oauth_retries_etxtbsy_and_respects_cancel() {
        // 1. Non-ETXTBSY error fails immediately on attempt 1.
        let mut attempts = 0usize;
        let mut no_cancel: Option<&mut GdriveOauthCancelToken> = None;
        let err =
            spawn_rclone_oauth_with_etxtbsy_retry(&mut no_cancel, || -> std::io::Result<()> {
                attempts += 1;
                Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "missing rclone",
                ))
            })
            .await
            .unwrap_err();
        assert_eq!(err.code, "RCLONE_ERROR");
        assert_eq!(attempts, 1);

        // 2. Transient Unix ETXTBSY (errno 26) retries and succeeds on attempt 3.
        #[cfg(unix)]
        {
            let mut busy_attempts = 0usize;
            let mut no_cancel: Option<&mut GdriveOauthCancelToken> = None;
            let val = spawn_rclone_oauth_with_etxtbsy_retry(&mut no_cancel, || {
                busy_attempts += 1;
                if busy_attempts < 3 {
                    Err(std::io::Error::from_raw_os_error(26))
                } else {
                    Ok("spawned")
                }
            })
            .await
            .expect("transient ETXTBSY should recover on retry");
            assert_eq!(val, "spawned");
            assert_eq!(busy_attempts, 3);

            // 3. Persistent ETXTBSY exhausts all 6 attempts and returns RCLONE_ERROR.
            let mut exhausted_attempts = 0usize;
            let mut no_cancel: Option<&mut GdriveOauthCancelToken> = None;
            let exhausted_err = spawn_rclone_oauth_with_etxtbsy_retry(
                &mut no_cancel,
                || -> std::io::Result<()> {
                    exhausted_attempts += 1;
                    Err(std::io::Error::from_raw_os_error(26))
                },
            )
            .await
            .unwrap_err();
            assert_eq!(exhausted_err.code, "RCLONE_ERROR");
            assert_eq!(exhausted_attempts, 6);

            // 4. Cancellation fired during ETXTBSY backoff returns GDRIVE_OAUTH_CANCELLED promptly.
            let (cancel_tx, mut cancel_tok) = GdriveOauthCancelToken::new();
            let mut cancel_attempts = 0usize;
            let mut cancel_opt = Some(&mut cancel_tok);
            let cancel_err = spawn_rclone_oauth_with_etxtbsy_retry(
                &mut cancel_opt,
                || -> std::io::Result<()> {
                    cancel_attempts += 1;
                    let _ = cancel_tx.send(true);
                    Err(std::io::Error::from_raw_os_error(26))
                },
            )
            .await
            .unwrap_err();
            assert_eq!(cancel_err.code, "GDRIVE_OAUTH_CANCELLED");
            assert_eq!(cancel_attempts, 1);
        }
    }
}
