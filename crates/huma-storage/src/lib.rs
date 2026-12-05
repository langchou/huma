//! Huma v2 Storage Plane (`ObjectStore`), Pure-Rust Cloud/Local Backends, Real Quota Policy,
//! Mode A Zero-Server High-Concurrency Per-Writer WAL Sync Engine, and Mode B Enterprise
//! `huma-server` Client (`ARCHITECTURE_V2.md` §5, `PHASE1_SPEC.md` §5.3).

pub mod mode_a;
pub mod mode_b;
pub mod proxy;
pub mod quota;
pub mod stores;
pub mod url;

use huma_core::error::CoreError;
use huma_core::ids::ContentHash;
use huma_core::model::HwalEvent;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::str::FromStr;
use thiserror::Error;
use uuid::Uuid;

pub use mode_a::{
    BidirectionalSyncReport, EpochDocument, EpochSnapshot, HydrateHeadReport, HydrationMode,
    ModeACatalog, ModeACatalogOptions, ModeASyncEngine, PullProgress, PullProgressCallback,
    PullReport, PushOptions, PushProgress, PushProgressCallback, PushReport, VaultEncryptionConfig,
    VaultManifest, WriterCursor,
};
pub use mode_b::{
    mode_b_org_key_scope, mode_b_org_vault_scope_key, normalize_server_url, replay_events_into_db,
    resolve_mode_b_passphrase_cipher, unlock_passphrase_provider_with_meta, CipherMode,
    ModeBConfig, ModeBKmsKeyProvider, ModeBObjectKind, ModeBPresignObjectSpec, ModeBPresignRequest,
    ModeBPresignResponse, ModeBPresignedObject, ModeBPullReport, ModeBPushReport, ModeBPushRequest,
    ModeBRegisteredObject, ModeBSearchResponse, ModeBSearchableTurn, ModeBServerCatalog,
    ModeBServerSessionSearchHit, ModeBServerTurnSearchHit, ModeBSseEvent, ModeBSseSubscription,
    ModeBSyncEngine, ModeBSyncReport, ModeBVaultKeyGetResponse, ModeBVaultKeyPutResponse,
    ObjectCodec, PresignOp, UnwrappedProjectDek,
};
pub use proxy::{
    apply_proxy_env_to_tokio_command, apply_proxy_to_reqwest_builder, discover_system_proxy_config,
    normalize_proxy_url_for_go_subprocess, parse_macos_scutil_proxy,
    parse_macos_scutil_proxy_config, parse_windows_reg_proxy_config, proxy_env_vars_for_subprocess,
    resolve_effective_proxy, resolve_effective_proxy_config, sanitize_proxy_url, SystemProxyConfig,
};
#[cfg(target_os = "macos")]
pub use proxy::discover_macos_system_proxy;
pub use quota::{
    build_quota_report, evaluate_quota, format_bytes_human, is_gdrive_paid_or_unlimited,
    resolve_gdrive_quota_policy, summarize_remote_storage, QuotaEvaluation, QuotaExceedAction,
    QuotaReport, RemoteQuotaPolicy, RemoteQuotaPreset, RemoteStorageBreakdown,
    CLOUDFLARE_R2_FREE_CLASS_A_OPS, CLOUDFLARE_R2_FREE_CLASS_B_OPS,
    CLOUDFLARE_R2_FREE_STORAGE_BYTES, CLOUDFLARE_R2_SAFE_CAP_BYTES,
    GOOGLE_DRIVE_FREE_STORAGE_BYTES, GOOGLE_DRIVE_FREE_STORAGE_GIB,
    GOOGLE_DRIVE_FREE_TIER_DETECT_MAX_BYTES, GOOGLE_DRIVE_SAFE_CAP_BYTES,
};
pub use stores::{
    create_object_store, extract_rclone_error, GoogleDriveConfig, GoogleDriveObjectStore,
    InMemoryObjectStore, LocalObjectStore, MemoryStoreMetrics, RcloneConfig, RcloneObjectStore,
    S3Config, S3ObjectStore, WebdavConfig, WebdavObjectStore,
};
pub use url::{
    parse_remote_url, GDriveCredentials, GdriveSpace, HumaServerCredentials, ParsedRemoteUrl,
    RemoteConfig, RemoteCredentials, S3Credentials, S3Provider, WebDavCredentials,
};

// ---------------------------------------------------------------------------
// Error & Result
// ---------------------------------------------------------------------------

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("core error: {0}")]
    Core(#[from] CoreError),

    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),

    #[error("serialization error: {0}")]
    Serialization(String),

    #[error("object not found: {key}")]
    NotFound { key: String },

    #[error("conditional put precondition failed for key: {key}")]
    PreconditionFailed { key: String },

    #[error("authentication or authorization failed: {0}")]
    Auth(String),

    #[error("remote rate limited or quota exceeded: {0}")]
    QuotaOrRateLimit(String),

    #[error("network/transport error: {0}")]
    Transport(String),

    #[error("invalid remote configuration: {0}")]
    InvalidConfig(String),

    #[error("unsupported storage operation: {0}")]
    Unsupported(String),

    #[error("{0}")]
    Other(String),
}

impl StorageError {
    pub fn error_code(&self) -> &'static str {
        match self {
            Self::Core(_) => "STORAGE_CORE",
            Self::Io(_) => "STORAGE_IO",
            Self::Serialization(_) => "STORAGE_SERIALIZATION",
            Self::NotFound { .. } => "STORAGE_NOT_FOUND",
            Self::PreconditionFailed { .. } => "STORAGE_PRECONDITION_FAILED",
            Self::Auth(_) => "STORAGE_AUTH",
            Self::QuotaOrRateLimit(_) => "STORAGE_QUOTA_OR_RATE_LIMIT",
            Self::Transport(_) => "STORAGE_TRANSPORT",
            Self::InvalidConfig(_) => "STORAGE_INVALID_CONFIG",
            Self::Unsupported(_) => "STORAGE_UNSUPPORTED",
            Self::Other(_) => "STORAGE_OTHER",
        }
    }

    /// Returns `true` when this error represents an HTTP `403 Forbidden` / RBAC / KMS denial.
    pub fn is_forbidden(&self) -> bool {
        matches!(self, Self::Auth(msg) if msg.contains("HTTP 403"))
    }
}

impl From<serde_json::Error> for StorageError {
    fn from(err: serde_json::Error) -> Self {
        Self::Serialization(err.to_string())
    }
}

pub type StorageResult<T> = Result<T, StorageError>;

// ---------------------------------------------------------------------------
// ObjectStore DTOs & Trait (PHASE1_SPEC.md §5.3)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RemoteKind {
    #[serde(rename = "s3")]
    S3,
    #[serde(rename = "cf-r2")]
    CfR2,
    #[serde(rename = "oss")]
    Oss,
    #[serde(rename = "webdav")]
    WebDav,
    #[serde(rename = "gdrive")]
    GDrive,
    #[serde(rename = "local")]
    Local,
    #[serde(rename = "rclone")]
    Rclone,
    #[serde(rename = "huma-server")]
    HumaServer,
}

impl RemoteKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::S3 => "s3",
            Self::CfR2 => "cf-r2",
            Self::Oss => "oss",
            Self::WebDav => "webdav",
            Self::GDrive => "gdrive",
            Self::Local => "local",
            Self::Rclone => "rclone",
            Self::HumaServer => "huma-server",
        }
    }
}

impl fmt::Display for RemoteKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for RemoteKind {
    type Err = StorageError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim() {
            "s3" => Ok(Self::S3),
            "cf-r2" | "r2" => Ok(Self::CfR2),
            "oss" => Ok(Self::Oss),
            "webdav" => Ok(Self::WebDav),
            "gdrive" => Ok(Self::GDrive),
            "local" => Ok(Self::Local),
            "rclone" => Ok(Self::Rclone),
            "huma-server" => Ok(Self::HumaServer),
            other => Err(StorageError::InvalidConfig(format!(
                "unknown remote kind: '{other}'"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifyReport {
    pub ok: bool,
    pub kind: RemoteKind,
    pub latency_ms: u64,
    pub supports_conditional_put: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<String>,
}

/// Live storage capacity reported directly by the remote provider (e.g., Google Drive `about`,
/// `rclone about --json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderStorageQuota {
    pub total_bytes: Option<u64>,
    pub used_bytes: Option<u64>,
    pub free_bytes: Option<u64>,
    pub trashed_bytes: Option<u64>,
    pub unlimited: bool,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectPayload {
    pub bytes: Vec<u8>,
    pub etag: Option<String>,
    pub content_type: Option<String>,
    pub last_modified: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PutOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    /// When `true` and supported by backend, fail with [`StorageError::PreconditionFailed`]
    /// if the target key already exists (`If-None-Match: *`).
    #[serde(default)]
    pub if_none_match: bool,
    /// Optional ETag precondition (`If-Match: <etag>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub if_match: Option<String>,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PutReceipt {
    pub key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    pub bytes_written: u64,
    pub created: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjectMeta {
    pub key: String,
    pub size_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_modified: Option<String>,
}

/// Immutable object storage plane (`PHASE1_SPEC.md` §5.3).
///
/// Daily sync paths are strictly append-only; [`ObjectStore::delete`] is ONLY invoked by
/// user-initiated explicit GC after the configured grace period.
#[async_trait::async_trait]
pub trait ObjectStore: Send + Sync {
    fn kind(&self) -> RemoteKind;
    fn supports_conditional_put(&self) -> bool;

    async fn verify(&self) -> StorageResult<VerifyReport>;
    async fn get(&self, key: &str) -> StorageResult<Option<ObjectPayload>>;

    /// Downloads a batch of objects with bounded concurrency, returning a map keyed by each
    /// requested key (`None` when the key does not exist on the remote).
    ///
    /// Backends that benefit from single-process bulk transfer (such as [`RcloneObjectStore`] via
    /// `rclone copy --files-from-raw`) override this method; all other backends inherit bounded
    /// concurrent per-object [`ObjectStore::get`] calls.
    async fn get_many(
        &self,
        keys: &[String],
        concurrency: usize,
    ) -> StorageResult<HashMap<String, Option<ObjectPayload>>> {
        use futures_util::stream::{self, StreamExt, TryStreamExt};

        if keys.is_empty() {
            return Ok(HashMap::new());
        }

        let mut unique_keys: Vec<String> = Vec::with_capacity(keys.len());
        let mut seen: HashSet<&str> = HashSet::with_capacity(keys.len());
        for key in keys {
            if seen.insert(key.as_str()) {
                unique_keys.push(key.clone());
            }
        }

        let pairs: Vec<(String, Option<ObjectPayload>)> = stream::iter(unique_keys)
            .map(|key| async move {
                let payload = self.get(&key).await?;
                Ok::<(String, Option<ObjectPayload>), StorageError>((key, payload))
            })
            .buffer_unordered(concurrency.max(1))
            .try_collect()
            .await?;

        Ok(pairs.into_iter().collect())
    }

    /// Reads an exact byte slice `[offset .. offset + length)` of an object without downloading
    /// the entire payload whenever the backend supports native byte-range reads.
    ///
    /// Returns `Ok(None)` if `key` does not exist. Default implementation falls back to
    /// [`ObjectStore::get`] and slices in memory.
    async fn get_range(
        &self,
        key: &str,
        offset: u64,
        length: u64,
    ) -> StorageResult<Option<Vec<u8>>> {
        let Some(payload) = self.get(key).await? else {
            return Ok(None);
        };
        Ok(Some(stores::slice_range_bytes(
            &payload.bytes,
            offset,
            length,
        )?))
    }

    async fn put(&self, key: &str, bytes: Vec<u8>, opts: PutOptions) -> StorageResult<PutReceipt>;

    /// Uploads a batch of immutable objects with bounded concurrency.
    ///
    /// Backends that benefit from staging + bulk transfer (such as [`RcloneObjectStore`] via a
    /// single `rclone copy`) override this method; all other backends inherit bounded concurrent
    /// per-object [`ObjectStore::put`] calls.
    async fn put_many(
        &self,
        items: Vec<(String, Vec<u8>, PutOptions)>,
        concurrency: usize,
    ) -> StorageResult<Vec<PutReceipt>> {
        use futures_util::stream::{self, StreamExt, TryStreamExt};

        if items.is_empty() {
            return Ok(Vec::new());
        }
        stream::iter(items)
            .map(|(key, bytes, opts)| async move { self.put(&key, bytes, opts).await })
            .buffer_unordered(concurrency.max(1))
            .try_collect()
            .await
    }

    async fn exists(&self, key: &str) -> StorageResult<bool>;
    async fn list_prefix(&self, prefix: &str) -> StorageResult<Vec<ObjectMeta>>;
    async fn delete(&self, key: &str) -> StorageResult<()>;

    /// Optional live provider storage quota probe (e.g., Google Drive `about`, `rclone about`).
    async fn storage_quota(&self) -> StorageResult<Option<ProviderStorageQuota>> {
        Ok(None)
    }
}

// ---------------------------------------------------------------------------
// SyncCatalog DTOs & Trait (PHASE1_SPEC.md §5.3)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PushBatch {
    pub writer_device_id: String,
    pub events: Vec<HwalEvent>,
    /// Encoded/encrypted `.hpack` blobs keyed by their pack `ContentHash`.
    pub packs: Vec<(ContentHash, Vec<u8>)>,
    /// Encoded/encrypted `.hchk` blobs keyed by their chunk `ContentHash`.
    pub chunks: Vec<(ContentHash, Vec<u8>)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PushAck {
    pub accepted_event_ids: Vec<Uuid>,
    /// Updated writer WAL segment name (Mode A) or monotonic `server_seq` string (Mode B).
    pub cursor_value: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_seq: Option<u64>,
    pub deduped_objects: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncCursorSet {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub epoch_cursor: Option<String>,
    /// Mode A: `writer_device_id -> latest_wal_filename`.
    #[serde(default)]
    pub writer_cursors: BTreeMap<String, String>,
    /// Mode B: `project_id -> latest_server_seq`.
    #[serde(default)]
    pub server_project_cursors: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullBatch {
    pub events: Vec<HwalEvent>,
    pub updated_cursors: SyncCursorSet,
    pub has_more: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactOptions {
    pub dry_run: bool,
    /// Zstd compression level for compacted `.hepoch` baselines (default: 9 per `PHASE1_SPEC.md` §1.3).
    pub zstd_level: i32,
    pub min_wal_segments: usize,
}

impl Default for CompactOptions {
    fn default() -> Self {
        Self {
            dry_run: true,
            zstd_level: 9,
            min_wal_segments: 1,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactReport {
    pub dry_run: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub epoch_id: Option<String>,
    pub wal_segments_compacted: usize,
    pub events_compacted: usize,
    pub bytes_written: u64,
    /// Number of small L0 `Text` `.hpak` packfiles consolidated into L1 packfiles during compaction.
    #[serde(default)]
    pub packfiles_compacted: usize,
    /// Number of consolidated L1 `Text` `.hpak` packfiles written (or planned in `dry_run`).
    #[serde(default)]
    pub l1_packfiles_created: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GcOptions {
    pub dry_run: bool,
    /// Safety grace window before deleting old WAL segments or orphan chunks (default: 7 days, ADR-7).
    pub grace_period_days: u32,
    pub prune_old_wals: bool,
    pub prune_orphan_chunks: bool,
}

impl Default for GcOptions {
    fn default() -> Self {
        Self {
            dry_run: true,
            grace_period_days: 7,
            prune_old_wals: true,
            prune_orphan_chunks: true,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GcReport {
    pub dry_run: bool,
    pub wals_deleted: usize,
    pub chunks_deleted: usize,
    /// Number of unreferenced/superseded `.hpak` packfiles deleted past the grace window.
    #[serde(default)]
    pub packfiles_deleted: usize,
    pub bytes_reclaimed: u64,
    pub skipped_within_grace: usize,
}

/// Pluggable directory/control-plane trait shared by Mode A (Per-Writer WAL) and Mode B
/// (`huma-server`, `PHASE1_SPEC.md` §5.3).
#[async_trait::async_trait]
pub trait SyncCatalog: Send + Sync {
    async fn push_events(&self, batch: PushBatch) -> StorageResult<PushAck>;
    async fn pull_events(&self, cursor: &SyncCursorSet) -> StorageResult<PullBatch>;
    async fn fetch_pack(&self, pack_hash: &str) -> StorageResult<Vec<u8>>;
    async fn fetch_chunks(&self, chunk_hashes: &[String]) -> StorageResult<Vec<(String, Vec<u8>)>>;
    async fn compact_explicit(&self, opts: CompactOptions) -> StorageResult<CompactReport>;
    async fn gc_explicit(&self, opts: GcOptions) -> StorageResult<GcReport>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_kind_and_storage_dtos_round_trip() {
        for kind in [
            RemoteKind::S3,
            RemoteKind::CfR2,
            RemoteKind::Oss,
            RemoteKind::WebDav,
            RemoteKind::GDrive,
            RemoteKind::Local,
            RemoteKind::Rclone,
            RemoteKind::HumaServer,
        ] {
            let s = kind.as_str();
            assert_eq!(RemoteKind::from_str(s).unwrap(), kind);
            let json = serde_json::to_string(&kind).unwrap();
            let parsed: RemoteKind = serde_json::from_str(&json).unwrap();
            assert_eq!(parsed, kind);
        }

        let gc = GcOptions::default();
        assert!(gc.dry_run);
        assert_eq!(gc.grace_period_days, 7);

        let compact = CompactOptions::default();
        assert!(compact.dry_run);
        assert_eq!(compact.zstd_level, 9);
    }
}
