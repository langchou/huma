//! Mode B Enterprise Sync Catalog Server Client, SSE Real-Time Streamer, and Sync Engine
//! (`ARCHITECTURE_V2.md` §5.3 & §6, ADR-6, ADR-8, ADR-10).
//!
//! Control plane & data plane remain strictly separated:
//! - Metadata, presign deduplication, RBAC, KMS DEK unwrap, search, and live SSE change
//!   notifications speak HTTP/JSON/SSE to `crates/huma-server` (`/v2/...`).
//! - Large `.hpack` and `.hchk` CAS objects stream directly between this client and the
//!   enterprise S3 / Cloudflare R2 / MinIO / Aliyun OSS bucket over short-lived SigV4
//!   presigned URLs — zero blob traffic passes through `huma-server`.
//! - Supports Plaintext, Zero-Knowledge E2EE (`PassphraseKeyProvider` / `X25519KeyProvider`),
//!   and Enterprise KMS (`POST /v2/kms/unwrap` with zero cross-call plaintext DEK caching so
//!   offboarding revocation takes effect immediately).

use crate::mode_a::codec::VaultEncryptionConfig;
use crate::mode_a::engine::{HydrateHeadReport, HydrationMode};
use crate::stores::{compute_retry_delay, is_transient_status, sanitize_error_snippet};
use crate::url::{parse_remote_url, ParsedRemoteUrl};
use crate::{
    CompactOptions, CompactReport, GcOptions, GcReport, PullBatch, PushAck, PushBatch,
    StorageError, StorageResult, SyncCatalog, SyncCursorSet, VerifyReport,
};
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use chrono::Utc;
use futures_util::stream::{self, Stream, StreamExt, TryStreamExt};
use huma_core::cas::{decode_hchk1, decode_hpack1, CasStore, LocalCasStore};
use huma_core::crypto::envelope::{
    decrypt_humaenc2, decrypt_humaenc2_with_key, encrypt_humaenc2_with_level, has_humaenc2_magic,
    parse_humaenc2_header,
};
use huma_core::crypto::providers::{
    format_versioned_key_id, Argon2Config, PassphraseKeyProvider,
};
use huma_core::db::{LocalChunkRecord, RemoteObjectRecord, SyncCursorRecord, V2Database};
use huma_core::error::{CoreError, CoreResult};
use huma_core::hash::hash_chunk;
use huma_core::hlc::{Hlc, HlcClock, HlcDriftWarning};
use huma_core::ids::{ContentHash, HarnessId, HeadId, OrgId, ProjectId, SessionId};
use huma_core::model::{
    ArtifactKind, DlpStatus, EncTier, HwalEvent, HwalEventPayload, HwalSegment, KeyScope,
    TurnObject, TurnRole, VaultKeyMeta, VaultKeyStatus,
};
use huma_core::traits::{ActiveDek, KeyProvider, PackEntryKind};
use huma_core::wal::{
    apply_hwal_segment_with_cas, outbox_record_to_hwal_event, HwalApplyReport,
};
use reqwest::header::{ACCEPT, AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE};
use reqwest::{Client, Response, StatusCode};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::sync::{mpsc, watch, Mutex};
use tokio::task::JoinHandle;
use url::Url;
use uuid::Uuid;

const DEFAULT_TIMEOUT_SECS: u64 = 30;
const DEFAULT_CONCURRENCY: usize = 8;
const DEFAULT_PULL_PAGE_LIMIT: usize = 500;
const DEFAULT_OUTBOX_BATCH_LIMIT: usize = 500;
const PRESIGN_BATCH_SIZE: usize = 256;
const PRESIGNED_OBJECT_MAX_RETRIES: usize = 3;
const PRESIGNED_RETRY_BASE_MS: u64 = 150;
const DEFAULT_MODE_B_REMOTE_NAME: &str = "mode-b";

// ---------------------------------------------------------------------------
// 1. Configuration & Dual-Tier Cipher / ObjectCodec
// ---------------------------------------------------------------------------

/// Encryption policy for Mode B Enterprise Sync (`ARCHITECTURE_V2.md` §6, ADR-10).
#[derive(Clone, Default)]
pub enum CipherMode {
    /// Unencrypted CAS wire objects (`.hpack`/`.hchk` uploaded directly without `HUMAENC2`).
    #[default]
    Plaintext,
    /// Zero-Knowledge E2EE (`EncTier::E2eePassphrase` or `EncTier::E2eeX25519`).
    ///
    /// Keys remain strictly client-side; `huma-server` never sees DEKs and NEVER receives
    /// plaintext `searchableTurns` during push.
    ZeroKnowledgeE2ee {
        key_provider: Arc<dyn KeyProvider>,
        key_scope: KeyScope,
        enc_tier: EncTier,
    },
    /// Enterprise KMS (`EncTier::EnterpriseKms`).
    ///
    /// DEKs are unwrapped live from `POST /v2/kms/unwrap` (or an explicit custom
    /// `key_provider_override`) and wrapped in `HUMAENC2` envelopes before direct S3 upload.
    /// Plaintext DEKs are NEVER cached across sync calls so offboarding revocations take
    /// effect immediately.
    EnterpriseKms {
        /// Optional explicit DEK version (e.g. `Some(1)` -> `proj:<project_id>:v1`);
        /// `None` unwraps the project's currently active KMS DEK.
        key_version: Option<u32>,
        /// Optional override `KeyProvider` (when `None`, uses live `POST /v2/kms/unwrap`).
        key_provider_override: Option<Arc<dyn KeyProvider>>,
    },
}

impl fmt::Debug for CipherMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Plaintext => f.write_str("CipherMode::Plaintext"),
            Self::ZeroKnowledgeE2ee {
                key_scope,
                enc_tier,
                ..
            } => f
                .debug_struct("CipherMode::ZeroKnowledgeE2ee")
                .field("key_scope", key_scope)
                .field("enc_tier", enc_tier)
                .finish(),
            Self::EnterpriseKms {
                key_version,
                key_provider_override,
            } => f
                .debug_struct("CipherMode::EnterpriseKms")
                .field("key_version", key_version)
                .field("has_override_provider", &key_provider_override.is_some())
                .finish(),
        }
    }
}

impl CipherMode {
    pub fn plaintext() -> Self {
        Self::Plaintext
    }

    pub fn e2ee_passphrase(key_provider: Arc<dyn KeyProvider>, key_scope: KeyScope) -> Self {
        Self::ZeroKnowledgeE2ee {
            key_provider,
            key_scope,
            enc_tier: EncTier::E2eePassphrase,
        }
    }

    pub fn e2ee_x25519(key_provider: Arc<dyn KeyProvider>, key_scope: KeyScope) -> Self {
        Self::ZeroKnowledgeE2ee {
            key_provider,
            key_scope,
            enc_tier: EncTier::E2eeX25519,
        }
    }

    pub fn enterprise_kms() -> Self {
        Self::EnterpriseKms {
            key_version: None,
            key_provider_override: None,
        }
    }

    pub fn enterprise_kms_version(key_version: u32) -> Self {
        Self::EnterpriseKms {
            key_version: Some(key_version),
            key_provider_override: None,
        }
    }

    pub fn enterprise_kms_with_provider(key_provider: Arc<dyn KeyProvider>) -> Self {
        Self::EnterpriseKms {
            key_version: None,
            key_provider_override: Some(key_provider),
        }
    }

    /// Converts an existing Mode A [`VaultEncryptionConfig`] into an equivalent [`CipherMode`].
    pub fn from_vault_encryption(enc: VaultEncryptionConfig) -> Self {
        match enc {
            VaultEncryptionConfig::Plaintext => Self::Plaintext,
            VaultEncryptionConfig::Encrypted {
                key_provider,
                key_scope,
                enc_tier,
                ..
            } => match enc_tier {
                EncTier::EnterpriseKms => Self::EnterpriseKms {
                    key_version: None,
                    key_provider_override: Some(key_provider),
                },
                EncTier::E2eePassphrase | EncTier::E2eeX25519 => Self::ZeroKnowledgeE2ee {
                    key_provider,
                    key_scope,
                    enc_tier,
                },
            },
        }
    }

    pub fn is_encrypted(&self) -> bool {
        !matches!(self, Self::Plaintext)
    }

    pub fn enc_tier(&self) -> Option<EncTier> {
        match self {
            Self::Plaintext => None,
            Self::ZeroKnowledgeE2ee { enc_tier, .. } => Some(*enc_tier),
            Self::EnterpriseKms { .. } => Some(EncTier::EnterpriseKms),
        }
    }

    /// Returns `true` ONLY for [`CipherMode::EnterpriseKms`]. Zero-knowledge E2EE projects
    /// must NEVER transmit plaintext turn bodies to `huma-server` for indexing.
    pub fn allows_server_search_indexing(&self) -> bool {
        matches!(self, Self::EnterpriseKms { .. })
    }
}

/// Reusable CAS object wire codec supporting Plaintext, Zero-Knowledge E2EE (`HUMAENC2`),
/// and Enterprise KMS (`HUMAENC2` backed by live `/v2/kms/unwrap`).
#[derive(Debug, Clone)]
pub struct ObjectCodec {
    cipher_mode: CipherMode,
}

impl ObjectCodec {
    pub fn new(cipher_mode: CipherMode) -> Self {
        Self { cipher_mode }
    }

    pub fn cipher_mode(&self) -> &CipherMode {
        &self.cipher_mode
    }

    /// Encodes already-compressed local CAS wire bytes (`.hpack` / `.hchk`) for upload to
    /// enterprise object storage.
    pub async fn encode_cas_object(
        &self,
        cas_wire: &[u8],
        kms_dek: Option<&ActiveDek>,
    ) -> StorageResult<Vec<u8>> {
        match &self.cipher_mode {
            CipherMode::Plaintext => Ok(cas_wire.to_vec()),
            CipherMode::ZeroKnowledgeE2ee {
                key_provider,
                key_scope,
                enc_tier,
            } => {
                let vault_enc = VaultEncryptionConfig::encrypted(
                    Arc::clone(key_provider),
                    key_scope.clone(),
                    *enc_tier,
                    None,
                );
                vault_enc.encode_cas_object(cas_wire).await
            }
            CipherMode::EnterpriseKms {
                key_provider_override,
                ..
            } => {
                if let Some(dek) = kms_dek {
                    return encrypt_humaenc2_with_level(cas_wire, dek, false, 3).map_err(|e| {
                        StorageError::Auth(format!("HUMAENC2 KMS encryption failed: {e}"))
                    });
                }
                if let Some(provider) = key_provider_override {
                    let dek = provider
                        .active_dek(&KeyScope::Vault("enterprise".to_string()))
                        .await
                        .map_err(|e| {
                            StorageError::Auth(format!("failed obtaining KMS DEK: {e}"))
                        })?;
                    return encrypt_humaenc2_with_level(cas_wire, &dek, false, 3).map_err(|e| {
                        StorageError::Auth(format!("HUMAENC2 KMS encryption failed: {e}"))
                    });
                }
                Err(StorageError::Auth(
                    "Enterprise KMS encryption requires an unwrapped project DEK".to_string(),
                ))
            }
        }
    }

    /// Decodes downloaded CAS object bytes back into local CAS wire framing, strictly rejecting
    /// plaintext/ciphertext mode mismatches.
    pub async fn decode_cas_object_with_resolver<F, Fut>(
        &self,
        remote_bytes: &[u8],
        resolve_kms_key: F,
    ) -> StorageResult<Vec<u8>>
    where
        F: FnOnce(String) -> Fut,
        Fut: std::future::Future<Output = StorageResult<ActiveDek>>,
    {
        let is_enc = has_humaenc2_magic(remote_bytes);
        match (&self.cipher_mode, is_enc) {
            (CipherMode::Plaintext, false) => Ok(remote_bytes.to_vec()),
            (CipherMode::Plaintext, true) => Err(StorageError::Auth(
                "remote CAS object is HUMAENC2 encrypted; configure E2EE or Enterprise KMS cipher_mode"
                    .to_string(),
            )),
            (CipherMode::ZeroKnowledgeE2ee { .. } | CipherMode::EnterpriseKms { .. }, false) => {
                Err(StorageError::Auth(
                    "encryption mismatch: expected HUMAENC2 object in encrypted project, found plaintext"
                        .to_string(),
                ))
            }
            (CipherMode::ZeroKnowledgeE2ee { key_provider, .. }, true) => {
                decrypt_humaenc2(remote_bytes, key_provider.as_ref())
                    .await
                    .map_err(|e| StorageError::Auth(format!("HUMAENC2 E2EE decryption failed: {e}")))
            }
            (
                CipherMode::EnterpriseKms {
                    key_provider_override,
                    ..
                },
                true,
            ) => {
                if let Some(provider) = key_provider_override {
                    return decrypt_humaenc2(remote_bytes, provider.as_ref())
                        .await
                        .map_err(|e| {
                            StorageError::Auth(format!("HUMAENC2 KMS decryption failed: {e}"))
                        });
                }
                let header = parse_humaenc2_header(remote_bytes).map_err(|e| {
                    StorageError::Auth(format!("invalid HUMAENC2 header on remote object: {e}"))
                })?;
                if header.tier != EncTier::EnterpriseKms {
                    return Err(StorageError::Auth(format!(
                        "encryption tier mismatch: remote object uses '{}', local configured 'enterprise_kms'",
                        header.tier
                    )));
                }
                let dek = resolve_kms_key(header.key_id).await?;
                decrypt_humaenc2_with_key(remote_bytes, &dek.key).map_err(|e| {
                    StorageError::Auth(format!("HUMAENC2 KMS decryption failed: {e}"))
                })
            }
        }
    }
}

/// Configuration for connecting to a Mode B `huma-server` control plane.
#[derive(Clone)]
pub struct ModeBConfig {
    /// Base URL of `huma-server` (e.g. `https://huma.corp.example` or `huma-server://...`),
    /// normalized without a trailing slash.
    pub server_url: String,
    /// Enterprise Bearer authentication token sent in `Authorization: Bearer <token>`.
    pub bearer_token: String,
    /// Optional explicit org identifier (when `None`, server derives org from the Bearer token).
    pub org_id: Option<String>,
    /// Target project identifier for scoped sync & presign operations.
    pub project_id: String,
    /// Stable local device identifier reported as `writerDeviceId` on pushes.
    pub device_id: String,
    /// Controls whether large native binary mirrors are lazy-loaded (`OnDemand`, default) or
    /// eagerly fetched during pull (`Eager`).
    pub hydration_mode: HydrationMode,
    /// Encryption policy (`Plaintext`, `ZeroKnowledgeE2ee`, or `EnterpriseKms`).
    pub cipher_mode: CipherMode,
    /// Request timeout in seconds for control-plane & direct presigned object HTTP operations
    /// (SSE streams intentionally omit total-request timeout).
    pub timeout_secs: u64,
}

impl fmt::Debug for ModeBConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ModeBConfig")
            .field("server_url", &self.server_url)
            .field("bearer_token", &"<redacted>")
            .field("org_id", &self.org_id)
            .field("project_id", &self.project_id)
            .field("device_id", &self.device_id)
            .field("hydration_mode", &self.hydration_mode)
            .field("cipher_mode", &self.cipher_mode)
            .field("timeout_secs", &self.timeout_secs)
            .finish()
    }
}

impl ModeBConfig {
    pub fn new(
        server_url: impl Into<String>,
        bearer_token: impl Into<String>,
        project_id: impl Into<String>,
        device_id: impl Into<String>,
    ) -> Self {
        let normalized = normalize_server_url(&server_url.into())
            .unwrap_or_else(|_| String::new());
        Self {
            server_url: normalized,
            bearer_token: bearer_token.into(),
            org_id: None,
            project_id: project_id.into(),
            device_id: device_id.into(),
            hydration_mode: HydrationMode::OnDemand,
            cipher_mode: CipherMode::Plaintext,
            timeout_secs: DEFAULT_TIMEOUT_SECS,
        }
    }

    pub fn with_org_id(mut self, org_id: impl Into<String>) -> Self {
        let trimmed = org_id.into().trim().to_string();
        self.org_id = (!trimmed.is_empty()).then_some(trimmed);
        self
    }

    pub fn with_hydration_mode(mut self, mode: HydrationMode) -> Self {
        self.hydration_mode = mode;
        self
    }

    pub fn with_cipher_mode(mut self, cipher_mode: CipherMode) -> Self {
        self.cipher_mode = cipher_mode;
        self
    }

    pub fn with_timeout_secs(mut self, timeout_secs: u64) -> Self {
        self.timeout_secs = timeout_secs.max(1);
        self
    }

    /// Validates and normalizes all fields, returning a normalized copy.
    pub fn validated(mut self) -> StorageResult<Self> {
        self.server_url = normalize_server_url(&self.server_url)?;
        self.bearer_token = self.bearer_token.trim().to_string();
        if self.bearer_token.is_empty() {
            return Err(StorageError::InvalidConfig(
                "ModeBConfig.bearer_token cannot be empty".to_string(),
            ));
        }
        if let Some(ref org) = self.org_id {
            let parsed = OrgId::new(org)?;
            self.org_id = Some(parsed.to_string());
        }
        let pid = ProjectId::new(&self.project_id)?;
        self.project_id = pid.to_string();
        self.device_id = self.device_id.trim().to_string();
        if self.device_id.is_empty() {
            return Err(StorageError::InvalidConfig(
                "ModeBConfig.device_id cannot be empty".to_string(),
            ));
        }
        if self.timeout_secs == 0 {
            self.timeout_secs = DEFAULT_TIMEOUT_SECS;
        }
        Ok(self)
    }
}

/// Normalizes `https://...`, `http://...`, or `huma-server://...` to a clean base HTTP URL
/// without a trailing slash.
pub fn normalize_server_url(raw: &str) -> StorageResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(StorageError::InvalidConfig(
            "ModeBConfig.server_url cannot be empty".to_string(),
        ));
    }
    let parsed = parse_remote_url(trimmed)?;
    match parsed {
        ParsedRemoteUrl::HumaServer { base_url, .. } => Ok(base_url.trim_end_matches('/').to_string()),
        other => Err(StorageError::InvalidConfig(format!(
            "expected http(s):// or huma-server:// URL for Mode B, got {} ({})",
            other.kind(),
            other.sanitized_url()
        ))),
    }
}

fn is_loopback_url(url_str: &str) -> bool {
    Url::parse(url_str)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
        .is_some_and(|host| host == "127.0.0.1" || host == "localhost" || host == "::1" || host == "[::1]")
}

// ---------------------------------------------------------------------------
// 2. Wire DTOs matching `crates/huma-server` `/v2/...` endpoints
// ---------------------------------------------------------------------------

/// Immutable CAS object kind hosted on the enterprise object store (`pack` or `chunk`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModeBObjectKind {
    Pack,
    Chunk,
}

impl ModeBObjectKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pack => "pack",
            Self::Chunk => "chunk",
        }
    }
}

/// Direction of a presigned object operation (`put` or `get`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PresignOp {
    Put,
    Get,
}

impl PresignOp {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Put => "put",
            Self::Get => "get",
        }
    }
}

/// Single object descriptor passed to `POST /v2/objects/presign`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModeBPresignObjectSpec {
    pub kind: ModeBObjectKind,
    pub hash: ContentHash,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
}

/// Batch request body for `POST /v2/objects/presign`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModeBPresignRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_id: Option<OrgId>,
    pub project_id: ProjectId,
    pub direction: PresignOp,
    pub objects: Vec<ModeBPresignObjectSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_in_secs: Option<u64>,
}

/// Per-object result returned by `POST /v2/objects/presign`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModeBPresignedObject {
    pub kind: ModeBObjectKind,
    pub hash: ContentHash,
    pub object_key: String,
    pub already_present: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
}

/// Batch response body returned by `POST /v2/objects/presign`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModeBPresignResponse {
    pub org_id: OrgId,
    pub project_id: ProjectId,
    pub direction: PresignOp,
    pub expires_in_secs: u64,
    pub items: Vec<ModeBPresignedObject>,
    pub deduped_count: usize,
}

/// Registered object metadata submitted alongside `POST /v2/sync/push`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModeBRegisteredObject {
    pub kind: ModeBObjectKind,
    pub hash: ContentHash,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object_key: Option<String>,
}

/// Optional Enterprise KMS searchable turn & PR provenance payload submitted on push.
///
/// Strictly omitted for Zero-Knowledge E2EE projects.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModeBSearchableTurn {
    pub project_id: ProjectId,
    pub session_id: SessionId,
    pub head_id: HeadId,
    pub turn_hash: ContentHash,
    pub role: TurnRole,
    pub source_harness: HarnessId,
    pub content_text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code_commit_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_url: Option<String>,
    pub created_at: String,
    pub hlc: Hlc,
}

/// HTTP request payload for `POST /v2/sync/push`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModeBPushRequest {
    pub writer_device_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
    #[serde(default)]
    pub events: Vec<HwalEvent>,
    #[serde(default)]
    pub objects: Vec<ModeBRegisteredObject>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enc_tier: Option<EncTier>,
    #[serde(default)]
    pub searchable_turns: Vec<ModeBSearchableTurn>,
}

/// Session hit returned by `GET /v2/search` (Enterprise KMS projects only).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModeBServerSessionSearchHit {
    pub project_id: ProjectId,
    pub session_id: SessionId,
    pub title: String,
    pub display_slug: String,
    pub origin_harness: String,
    pub updated_hlc: String,
    pub score: f64,
}

/// Turn hit returned by `GET /v2/search` (Enterprise KMS projects only).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModeBServerTurnSearchHit {
    pub project_id: ProjectId,
    pub session_id: SessionId,
    pub head_id: HeadId,
    pub turn_hash: ContentHash,
    pub role: String,
    pub source_harness: String,
    pub content_preview: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code_commit_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_url: Option<String>,
    pub created_at: String,
    pub score: f64,
}

/// Response body returned by `GET /v2/search`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModeBSearchResponse {
    pub query: String,
    pub sessions: Vec<ModeBServerSessionSearchHit>,
    pub turns: Vec<ModeBServerTurnSearchHit>,
    pub used_fts: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct KmsUnwrapRequestBody {
    #[serde(skip_serializing_if = "Option::is_none")]
    key_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    project_id: Option<ProjectId>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct KmsUnwrapResponseBody {
    key_id: String,
    enc_tier: EncTier,
    dek_b64: String,
    kek_ref: String,
    status: VaultKeyStatus,
}

/// Decoded Enterprise KMS DEK returned by `POST /v2/kms/unwrap`.
///
/// Underlying key material is held in [`ActiveDek`], which automatically zeroizes on drop
/// and redacts raw key bytes in `Debug` output.
#[derive(Debug, Clone)]
pub struct UnwrappedProjectDek {
    pub active_dek: ActiveDek,
    pub kek_ref: String,
    pub status: VaultKeyStatus,
}

impl UnwrappedProjectDek {
    pub fn key_id(&self) -> &str {
        &self.active_dek.key_id
    }

    pub fn enc_tier(&self) -> EncTier {
        self.active_dek.tier
    }

    pub fn key_bytes(&self) -> &[u8; 32] {
        &self.active_dek.key
    }

    pub fn into_active_dek(self) -> ActiveDek {
        self.active_dek
    }
}

/// Response body returned by `GET /v2/vault/key`.
///
/// Contains ONLY zero-knowledge wrapped key metadata (Argon2id salt + AES-GCM wrapped DEK);
/// the passphrase never leaves the client.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModeBVaultKeyGetResponse {
    pub org_id: OrgId,
    pub scope_key: String,
    pub vault_key: Option<VaultKeyMeta>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct VaultKeyPutRequestBody {
    #[serde(skip_serializing_if = "Option::is_none")]
    project_id: Option<ProjectId>,
    scope_key: String,
    vault_key: VaultKeyMeta,
}

/// Response body returned by `PUT /v2/vault/key` (atomic first-writer-wins canonical metadata).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModeBVaultKeyPutResponse {
    pub org_id: OrgId,
    pub scope_key: String,
    pub vault_key: VaultKeyMeta,
    pub created: bool,
}

/// Canonical Mode B org-scoped Zero-Knowledge E2EE vault scope key (`"org:<org_id>"`).
///
/// Intentionally decoupled from any local device `remote_name` so every device in the org
/// converges on the exact same Argon2id salt, `key_id`, and AES-GCM wrapped DEK.
pub fn mode_b_org_vault_scope_key(org_id: &str) -> String {
    let clean = org_id.trim();
    if clean.is_empty() {
        "org:default".to_string()
    } else {
        format!("org:{clean}")
    }
}

/// Canonical [`KeyScope`] for Mode B org-level Zero-Knowledge E2EE (`KeyScope::Vault("org:<org_id>")`).
pub fn mode_b_org_key_scope(org_id: &str) -> KeyScope {
    KeyScope::Vault(mode_b_org_vault_scope_key(org_id))
}

fn parse_argon2_kek_ref_params(kek_ref: &str) -> Option<(Argon2Config, [u8; 16])> {
    let parts: Vec<&str> = kek_ref.split(':').collect();
    if parts.len() != 4 || parts[0] != "argon2id" || parts[1] != "v19" {
        return None;
    }
    let mut m_cost = None;
    let mut t_cost = None;
    let mut p_cost = None;
    for kv in parts[2].split(',') {
        let (k, v) = kv.split_once('=')?;
        let parsed = v.parse::<u32>().ok()?;
        match k {
            "m" => m_cost = Some(parsed),
            "t" => t_cost = Some(parsed),
            "p" => p_cost = Some(parsed),
            _ => return None,
        }
    }
    let salt_vec = hex::decode(parts[3]).ok()?;
    if salt_vec.len() != 16 {
        return None;
    }
    let mut salt = [0u8; 16];
    salt.copy_from_slice(&salt_vec);
    Some((
        Argon2Config {
            m_cost_kib: m_cost?,
            t_cost: t_cost?,
            p_cost: p_cost?,
        },
        salt,
    ))
}

/// Unlocks a [`PassphraseKeyProvider`] with `(passphrase, canonical_meta)` and verifies the
/// passphrase successfully unwraps the wrapped DEK.
pub async fn unlock_passphrase_provider_with_meta(
    passphrase: &str,
    canonical_meta: &VaultKeyMeta,
    extra_cached_metas: Vec<VaultKeyMeta>,
) -> StorageResult<PassphraseKeyProvider> {
    let provider = if let Some((cfg, salt)) = parse_argon2_kek_ref_params(&canonical_meta.kek_ref) {
        PassphraseKeyProvider::with_salt_and_config(passphrase, salt, cfg, extra_cached_metas)
    } else {
        let p = PassphraseKeyProvider::new(passphrase)?;
        if !extra_cached_metas.is_empty() {
            p.import_key_metas(extra_cached_metas);
        }
        Ok(p)
    }
    .map_err(|e| StorageError::Auth(format!("failed initializing E2EE passphrase provider: {e}")))?;

    // Import canonical metadata last so it always wins as the active key for its scope.
    provider.import_key_metas(vec![canonical_meta.clone()]);

    provider
        .active_dek(&canonical_meta.scope)
        .await
        .map_err(|e| {
            StorageError::Auth(format!(
                "failed unlocking Zero-Knowledge E2EE vault key '{}' with passphrase: {e}",
                canonical_meta.key_id
            ))
        })?;

    Ok(provider)
}

/// Synchronizes and unlocks a Zero-Knowledge Mode B `e2ee-passphrase` [`CipherMode`] across
/// devices via `GET /v2/vault/key` + atomic first-writer-wins `PUT /v2/vault/key`:
/// 1. Fetches canonical `VaultKeyMeta` from `huma-server` (falling back to local SQLite
///    `vault_keys` when offline / transport-unreachable).
/// 2. If missing remotely, generates a candidate `VaultKeyMeta` under canonical
///    `mode_b_org_key_scope(org_id)` (NEVER local `remote_name`!) and atomically registers it via
///    `PUT /v2/vault/key`, adopting the server's returned canonical `VaultKeyMeta`.
/// 3. Unlocks [`PassphraseKeyProvider`] with `(passphrase, canonical_meta)` and caches
///    `canonical_meta` into local SQLite `vault_keys`.
pub async fn resolve_mode_b_passphrase_cipher(
    catalog: &ModeBServerCatalog,
    passphrase: &str,
    project_id: Option<&str>,
    db: Option<&V2Database>,
    argon2_config: Option<Argon2Config>,
) -> StorageResult<(CipherMode, VaultKeyMeta)> {
    let local_keys: Vec<VaultKeyMeta> = db
        .and_then(|d| d.list_vault_keys().ok())
        .unwrap_or_default()
        .into_iter()
        .filter(|k| k.enc_tier == EncTier::E2eePassphrase)
        .collect();

    let requested_scope_key = catalog
        .config()
        .org_id
        .as_deref()
        .map(mode_b_org_vault_scope_key);

    match catalog
        .get_vault_key(project_id, requested_scope_key.as_deref())
        .await
    {
        Ok(get_resp) => {
            if let Some(canonical_meta) = get_resp.vault_key {
                let provider =
                    unlock_passphrase_provider_with_meta(passphrase, &canonical_meta, local_keys)
                        .await?;
                if let Some(db) = db {
                    let _ = db.upsert_vault_key(&canonical_meta);
                }
                let scope = canonical_meta.scope.clone();
                let provider_arc: Arc<dyn KeyProvider> = Arc::new(provider);
                return Ok((CipherMode::e2ee_passphrase(provider_arc, scope), canonical_meta));
            }

            // Missing remotely: construct canonical org-level candidate under server-authoritative org_id.
            let scope_key = if get_resp.scope_key.trim().is_empty() {
                mode_b_org_vault_scope_key(get_resp.org_id.as_str())
            } else {
                get_resp.scope_key
            };
            let key_scope = KeyScope::Vault(scope_key.clone());

            let existing_local_candidate = local_keys
                .iter()
                .find(|k| k.scope == key_scope && k.status == VaultKeyStatus::Active)
                .cloned();

            let (candidate_meta, candidate_provider) = if let Some(local_meta) =
                existing_local_candidate
            {
                let p = unlock_passphrase_provider_with_meta(
                    passphrase,
                    &local_meta,
                    local_keys.clone(),
                )
                .await?;
                (local_meta, p)
            } else {
                let cfg = argon2_config.unwrap_or_default();
                let p = PassphraseKeyProvider::with_config(passphrase, cfg).map_err(|e| {
                    StorageError::Auth(format!("failed initializing E2EE passphrase provider: {e}"))
                })?;
                if !local_keys.is_empty() {
                    p.import_key_metas(local_keys.clone());
                }
                let active = p.active_dek(&key_scope).await.map_err(|e| {
                    StorageError::Auth(format!("failed provisioning E2EE Vault DEK: {e}"))
                })?;
                let meta = p
                    .export_key_metas()
                    .into_iter()
                    .find(|m| m.key_id == active.key_id)
                    .ok_or_else(|| {
                        StorageError::Other(
                            "PassphraseKeyProvider did not export newly provisioned VaultKeyMeta"
                                .to_string(),
                        )
                    })?;
                (meta, p)
            };

            let put_resp = catalog
                .put_or_get_vault_key(project_id, &scope_key, &candidate_meta)
                .await?;
            let canonical_meta = put_resp.vault_key;

            // If another device won a concurrent initialization race, unlock with the winning
            // canonical salt + wrapped DEK instead of keeping our losing local candidate!
            let provider = if canonical_meta == candidate_meta {
                candidate_provider
            } else {
                unlock_passphrase_provider_with_meta(passphrase, &canonical_meta, local_keys).await?
            };

            if let Some(db) = db {
                let _ = db.upsert_vault_key(&canonical_meta);
            }

            let scope = canonical_meta.scope.clone();
            let provider_arc: Arc<dyn KeyProvider> = Arc::new(provider);
            Ok((CipherMode::e2ee_passphrase(provider_arc, scope), canonical_meta))
        }
        Err(StorageError::Transport(transport_err)) => {
            // Offline fallback: reuse locally cached canonical VaultKeyMeta from SQLite `vault_keys`.
            let cached = requested_scope_key
                .as_deref()
                .and_then(|sk| {
                    let expected_scope = KeyScope::Vault(sk.to_string());
                    local_keys
                        .iter()
                        .find(|k| k.scope == expected_scope && k.status == VaultKeyStatus::Active)
                        .cloned()
                })
                .or_else(|| {
                    local_keys
                        .iter()
                        .find(|k| {
                            k.status == VaultKeyStatus::Active
                                && matches!(&k.scope, KeyScope::Vault(id) if id.starts_with("org:"))
                        })
                        .cloned()
                });

            let Some(cached_meta) = cached else {
                return Err(StorageError::Transport(transport_err));
            };

            let provider =
                unlock_passphrase_provider_with_meta(passphrase, &cached_meta, local_keys).await?;
            let scope = cached_meta.scope.clone();
            let provider_arc: Arc<dyn KeyProvider> = Arc::new(provider);
            Ok((CipherMode::e2ee_passphrase(provider_arc, scope), cached_meta))
        }
        Err(err) => Err(err),
    }
}

/// Real-time catalog change event received over `GET /v2/sync/stream` (SSE).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModeBSseEvent {
    pub org_id: OrgId,
    pub project_id: ProjectId,
    pub server_seq: u64,
    pub event_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_id: Option<HeadId>,
    pub writer_device_id: String,
    pub hlc: Hlc,
    pub created_at: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ServerErrorEnvelope {
    error: ServerErrorBody,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ServerErrorBody {
    code: String,
    message: String,
}

// ---------------------------------------------------------------------------
// 3. SSE Incremental Parser & Cancellable Subscription Handle
// ---------------------------------------------------------------------------

/// Incremental byte-level Server-Sent Events parser handling arbitrary TCP chunk splits,
/// CRLF/LF line endings, comment lines (`: ready`, `: keep-alive`), and multi-line `data:` frames.
#[derive(Debug, Default)]
struct SseFrameParser {
    byte_buf: Vec<u8>,
    event_name: Option<String>,
    event_id: Option<String>,
    data_lines: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RawSseFrame {
    event: Option<String>,
    id: Option<String>,
    data: String,
}

impl SseFrameParser {
    fn push_bytes(&mut self, chunk: &[u8]) -> Vec<RawSseFrame> {
        self.byte_buf.extend_from_slice(chunk);
        let mut frames = Vec::new();

        while let Some(newline_pos) = self.byte_buf.iter().position(|&b| b == b'\n') {
            let mut line_bytes: Vec<u8> = self.byte_buf.drain(..=newline_pos).collect();
            if line_bytes.last() == Some(&b'\n') {
                line_bytes.pop();
            }
            if line_bytes.last() == Some(&b'\r') {
                line_bytes.pop();
            }

            let line = String::from_utf8_lossy(&line_bytes);
            if line.is_empty() {
                if let Some(frame) = self.dispatch_frame() {
                    frames.push(frame);
                }
                continue;
            }
            // Comment lines (`: ready`, `: keep-alive`) are ignored per WHATWG SSE spec.
            if line.starts_with(':') {
                continue;
            }

            let (field, raw_value) = match line.split_once(':') {
                Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
                None => (line.as_ref(), ""),
            };

            match field {
                "event" => self.event_name = Some(raw_value.to_string()),
                "id" => {
                    if !raw_value.contains('\0') {
                        self.event_id = Some(raw_value.to_string());
                    }
                }
                "data" => self.data_lines.push(raw_value.to_string()),
                _ => {}
            }
        }

        frames
    }

    fn dispatch_frame(&mut self) -> Option<RawSseFrame> {
        let event = self.event_name.take();
        let id = self.event_id.take();
        if self.data_lines.is_empty() {
            return None;
        }
        let data = std::mem::take(&mut self.data_lines).join("\n");
        Some(RawSseFrame { event, id, data })
    }
}

/// Active Server-Sent Events subscription to `GET /v2/sync/stream` with clean cancellation.
///
/// Dropping the handle (or calling [`Self::cancel`]) immediately stops the background reader
/// task and closes the underlying HTTP stream without leaking tasks or sockets.
pub struct ModeBSseSubscription {
    rx: mpsc::Receiver<StorageResult<ModeBSseEvent>>,
    cancel_tx: watch::Sender<bool>,
    task: Option<JoinHandle<()>>,
}

impl fmt::Debug for ModeBSseSubscription {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ModeBSseSubscription")
            .field("active", &self.task.as_ref().is_some_and(|h| !h.is_finished()))
            .finish()
    }
}

impl ModeBSseSubscription {
    /// Receives the next live [`ModeBSseEvent`] from the server, or `None` when cancelled/closed.
    pub async fn next_event(&mut self) -> Option<StorageResult<ModeBSseEvent>> {
        self.rx.recv().await
    }

    /// Signals immediate shutdown and aborts the background SSE reader task cleanly.
    pub fn cancel(&mut self) {
        let _ = self.cancel_tx.send(true);
        if let Some(handle) = self.task.take() {
            handle.abort();
        }
        self.rx.close();
    }
}

impl Stream for ModeBSseSubscription {
    type Item = StorageResult<ModeBSseEvent>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.rx.poll_recv(cx)
    }
}

impl Drop for ModeBSseSubscription {
    fn drop(&mut self) {
        self.cancel();
    }
}

// ---------------------------------------------------------------------------
// 4. Live Enterprise KMS KeyProvider (`ModeBKmsKeyProvider`)
// ---------------------------------------------------------------------------

/// [`KeyProvider`] backed directly by `POST /v2/kms/unwrap` on a [`ModeBServerCatalog`].
///
/// Never caches plaintext DEKs across calls so offboarding revocations or KEK crypto-shredding
/// take effect immediately.
#[derive(Debug, Clone)]
pub struct ModeBKmsKeyProvider {
    catalog: ModeBServerCatalog,
    key_version: Option<u32>,
}

impl ModeBKmsKeyProvider {
    pub fn new(catalog: ModeBServerCatalog, key_version: Option<u32>) -> Self {
        Self {
            catalog,
            key_version,
        }
    }
}

#[async_trait::async_trait]
impl KeyProvider for ModeBKmsKeyProvider {
    async fn active_dek(&self, scope: &KeyScope) -> CoreResult<ActiveDek> {
        let project_id = match scope {
            KeyScope::Project(pid) => pid.as_str(),
            _ => self.catalog.config.project_id.as_str(),
        };
        let unwrapped = self
            .catalog
            .unwrap_project_dek(project_id, self.key_version)
            .await
            .map_err(|e| CoreError::Crypto(e.to_string()))?;
        Ok(unwrapped.into_active_dek())
    }

    async fn resolve_dek(&self, key_id: &str) -> CoreResult<[u8; 32]> {
        let unwrapped = self
            .catalog
            .unwrap_key_by_id(key_id)
            .await
            .map_err(|e| CoreError::Crypto(e.to_string()))?;
        Ok(*unwrapped.key_bytes())
    }

    async fn rotate_dek(&self, _scope: &KeyScope) -> CoreResult<ActiveDek> {
        Err(CoreError::Crypto(
            "Enterprise KMS DEK rotation is an org-admin server operation (POST /v2/admin/kms/rotate)"
                .to_string(),
        ))
    }
}

// ---------------------------------------------------------------------------
// 5. ModeBServerCatalog (`SyncCatalog` + Enterprise Control Plane Client)
// ---------------------------------------------------------------------------

/// Mode B Enterprise Sync Catalog client speaking HTTP/JSON/SSE to `crates/huma-server`
/// and streaming immutable CAS payloads directly to presigned S3/R2/MinIO/OSS URLs.
#[derive(Clone)]
pub struct ModeBServerCatalog {
    config: ModeBConfig,
    codec: ObjectCodec,
    http_client: Client,
    loopback_http_client: Client,
    sse_client: Client,
    concurrency: usize,
    pull_page_limit: usize,
}

impl fmt::Debug for ModeBServerCatalog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ModeBServerCatalog")
            .field("config", &self.config)
            .field("concurrency", &self.concurrency)
            .field("pull_page_limit", &self.pull_page_limit)
            .finish()
    }
}

impl ModeBServerCatalog {
    /// Creates a new validated Mode B client catalog from [`ModeBConfig`].
    pub fn new(config: ModeBConfig) -> StorageResult<Self> {
        let config = config.validated()?;
        let timeout = Duration::from_secs(config.timeout_secs.max(1));
        let connect_timeout = Duration::from_secs(config.timeout_secs.clamp(1, 15));
        let server_is_loopback = is_loopback_url(&config.server_url);

        let mut http_builder = Client::builder()
            .user_agent("huma-v2-mode-b/2.0")
            .connect_timeout(connect_timeout)
            .timeout(timeout)
            .pool_idle_timeout(Duration::from_secs(60))
            .tcp_nodelay(true);
        if server_is_loopback {
            http_builder = http_builder.no_proxy();
        }
        let http_client = http_builder
            .build()
            .map_err(|e| StorageError::Transport(format!("failed to build Mode B HTTP client: {e}")))?;

        let loopback_http_client = Client::builder()
            .user_agent("huma-v2-mode-b/2.0")
            .no_proxy()
            .connect_timeout(connect_timeout)
            .timeout(timeout)
            .pool_idle_timeout(Duration::from_secs(60))
            .tcp_nodelay(true)
            .build()
            .map_err(|e| {
                StorageError::Transport(format!("failed to build loopback HTTP client: {e}"))
            })?;

        let mut sse_builder = Client::builder()
            .user_agent("huma-v2-mode-b/2.0")
            .connect_timeout(connect_timeout)
            .tcp_nodelay(true);
        if server_is_loopback {
            sse_builder = sse_builder.no_proxy();
        }
        let sse_client = sse_builder
            .build()
            .map_err(|e| StorageError::Transport(format!("failed to build Mode B SSE client: {e}")))?;

        let codec = ObjectCodec::new(config.cipher_mode.clone());

        Ok(Self {
            config,
            codec,
            http_client,
            loopback_http_client,
            sse_client,
            concurrency: DEFAULT_CONCURRENCY,
            pull_page_limit: DEFAULT_PULL_PAGE_LIMIT,
        })
    }

    pub fn with_concurrency(mut self, concurrency: usize) -> Self {
        self.concurrency = concurrency.max(1);
        self
    }

    pub fn with_pull_page_limit(mut self, limit: usize) -> Self {
        self.pull_page_limit = limit.clamp(1, 5000);
        self
    }

    pub fn config(&self) -> &ModeBConfig {
        &self.config
    }

    pub fn codec(&self) -> &ObjectCodec {
        &self.codec
    }

    pub fn server_url(&self) -> &str {
        &self.config.server_url
    }

    pub fn concurrency(&self) -> usize {
        self.concurrency
    }

    pub fn pull_page_limit(&self) -> usize {
        self.pull_page_limit
    }

    /// Returns a [`ModeBKmsKeyProvider`] that unwraps Enterprise KMS DEKs live via this catalog.
    pub fn kms_key_provider(&self) -> ModeBKmsKeyProvider {
        let version = match self.config.cipher_mode {
            CipherMode::EnterpriseKms { key_version, .. } => key_version,
            _ => None,
        };
        ModeBKmsKeyProvider::new(self.clone(), version)
    }

    fn endpoint(&self, path: &str) -> String {
        format!("{}{}", self.config.server_url, path)
    }

    fn bearer_header(&self) -> String {
        format!("Bearer {}", self.config.bearer_token)
    }

    fn client_for_presigned_url(&self, url: &str) -> &Client {
        if is_loopback_url(url) {
            &self.loopback_http_client
        } else {
            &self.http_client
        }
    }

    /// Probes `GET /v2/health` and returns the server's [`VerifyReport`].
    pub async fn health(&self) -> StorageResult<VerifyReport> {
        let resp = self
            .http_client
            .get(self.endpoint("/v2/health"))
            .send()
            .await
            .map_err(|e| StorageError::Transport(format!("GET /v2/health failed: {e}")))?;
        decode_json_response(resp, "GET /v2/health").await
    }

    /// Calls `POST /v2/objects/presign` for the catalog's configured `project_id`.
    ///
    /// For `PresignOp::Put`, objects already present on the enterprise server return
    /// `already_present == true` and `url == None` (instant enterprise dedup).
    pub async fn presign_objects(
        &self,
        op: PresignOp,
        objects: &[ModeBPresignObjectSpec],
    ) -> StorageResult<ModeBPresignResponse> {
        self.presign_objects_for_project(&self.config.project_id, op, objects, None)
            .await
    }

    /// Calls `POST /v2/objects/presign` for an explicit `project_id` and optional TTL.
    pub async fn presign_objects_for_project(
        &self,
        project_id: &str,
        op: PresignOp,
        objects: &[ModeBPresignObjectSpec],
        expires_in_secs: Option<u64>,
    ) -> StorageResult<ModeBPresignResponse> {
        let pid = ProjectId::new(project_id)?;
        let org_id = self
            .config
            .org_id
            .as_deref()
            .map(OrgId::new)
            .transpose()?;

        let body = ModeBPresignRequest {
            org_id,
            project_id: pid,
            direction: op,
            objects: objects.to_vec(),
            expires_in_secs,
        };

        let resp = self
            .http_client
            .post(self.endpoint("/v2/objects/presign"))
            .header(AUTHORIZATION, self.bearer_header())
            .json(&body)
            .send()
            .await
            .map_err(|e| StorageError::Transport(format!("POST /v2/objects/presign failed: {e}")))?;
        decode_json_response(resp, "POST /v2/objects/presign").await
    }

    /// Calls `POST /v2/sync/push` directly with a structured [`ModeBPushRequest`].
    pub async fn push_sync_request(&self, req: &ModeBPushRequest) -> StorageResult<PushAck> {
        let resp = self
            .http_client
            .post(self.endpoint("/v2/sync/push"))
            .header(AUTHORIZATION, self.bearer_header())
            .json(req)
            .send()
            .await
            .map_err(|e| StorageError::Transport(format!("POST /v2/sync/push failed: {e}")))?;
        decode_json_response(resp, "POST /v2/sync/push").await
    }

    /// Calls `GET /v2/sync/pull?projectId=...&cursor=...&limit=...`.
    pub async fn pull_events_page(
        &self,
        project_id: Option<&str>,
        after_seq: u64,
        limit: Option<usize>,
    ) -> StorageResult<PullBatch> {
        let mut url = Url::parse(&self.endpoint("/v2/sync/pull")).map_err(|e| {
            StorageError::InvalidConfig(format!("invalid Mode B pull URL: {e}"))
        })?;
        {
            let mut pairs = url.query_pairs_mut();
            if let Some(pid) = project_id.map(str::trim).filter(|s| !s.is_empty()) {
                pairs.append_pair("projectId", pid);
            }
            pairs.append_pair("cursor", &after_seq.to_string());
            let page_limit = limit.unwrap_or(self.pull_page_limit).clamp(1, 5000);
            pairs.append_pair("limit", &page_limit.to_string());
        }

        let resp = self
            .http_client
            .get(url)
            .header(AUTHORIZATION, self.bearer_header())
            .send()
            .await
            .map_err(|e| StorageError::Transport(format!("GET /v2/sync/pull failed: {e}")))?;
        decode_json_response(resp, "GET /v2/sync/pull").await
    }

    /// Uploads raw or `HUMAENC2`-encoded bytes directly to an S3/R2/MinIO/OSS presigned `PUT` URL.
    ///
    /// Intentionally sends NO `huma-server` Bearer token so SigV4 query-string authentication
    /// succeeds cleanly against any S3-compatible provider.
    pub async fn upload_presigned_object(
        &self,
        presigned_url: &str,
        bytes: Vec<u8>,
    ) -> StorageResult<()> {
        let client = self.client_for_presigned_url(presigned_url);
        for attempt in 0..PRESIGNED_OBJECT_MAX_RETRIES {
            let resp = client
                .put(presigned_url)
                .header(CONTENT_TYPE, "application/octet-stream")
                .body(bytes.clone())
                .send()
                .await;

            match resp {
                Ok(r) if r.status().is_success() => return Ok(()),
                Ok(r) if is_transient_status(r.status()) && attempt + 1 < PRESIGNED_OBJECT_MAX_RETRIES => {
                    let retry_after = r
                        .headers()
                        .get("retry-after")
                        .and_then(|v| v.to_str().ok())
                        .map(ToString::to_string);
                    let delay = compute_retry_delay(
                        attempt,
                        PRESIGNED_RETRY_BASE_MS,
                        retry_after.as_deref(),
                    );
                    tokio::time::sleep(delay).await;
                }
                Ok(r) => return Err(map_presigned_http_error(r, "PUT", presigned_url).await),
                Err(e) if attempt + 1 < PRESIGNED_OBJECT_MAX_RETRIES => {
                    let delay = compute_retry_delay(attempt, PRESIGNED_RETRY_BASE_MS, None);
                    tracing::debug!("transient presigned PUT error (attempt {}): {e}", attempt + 1);
                    tokio::time::sleep(delay).await;
                }
                Err(e) => {
                    return Err(StorageError::Transport(format!(
                        "presigned PUT failed: {e}"
                    )));
                }
            }
        }
        Err(StorageError::Transport(
            "presigned PUT exhausted retries".to_string(),
        ))
    }

    /// Downloads raw or `HUMAENC2`-encoded bytes directly from an S3/R2/MinIO/OSS presigned `GET` URL.
    pub async fn download_presigned_object(&self, presigned_url: &str) -> StorageResult<Vec<u8>> {
        let client = self.client_for_presigned_url(presigned_url);
        for attempt in 0..PRESIGNED_OBJECT_MAX_RETRIES {
            let resp = client.get(presigned_url).send().await;

            match resp {
                Ok(r) if r.status().is_success() => {
                    let bytes = r.bytes().await.map_err(|e| {
                        StorageError::Transport(format!("failed reading presigned GET body: {e}"))
                    })?;
                    return Ok(bytes.to_vec());
                }
                Ok(r) if is_transient_status(r.status()) && attempt + 1 < PRESIGNED_OBJECT_MAX_RETRIES => {
                    let retry_after = r
                        .headers()
                        .get("retry-after")
                        .and_then(|v| v.to_str().ok())
                        .map(ToString::to_string);
                    let delay = compute_retry_delay(
                        attempt,
                        PRESIGNED_RETRY_BASE_MS,
                        retry_after.as_deref(),
                    );
                    tokio::time::sleep(delay).await;
                }
                Ok(r) => return Err(map_presigned_http_error(r, "GET", presigned_url).await),
                Err(e) if attempt + 1 < PRESIGNED_OBJECT_MAX_RETRIES => {
                    let delay = compute_retry_delay(attempt, PRESIGNED_RETRY_BASE_MS, None);
                    tracing::debug!("transient presigned GET error (attempt {}): {e}", attempt + 1);
                    tokio::time::sleep(delay).await;
                }
                Err(e) => {
                    return Err(StorageError::Transport(format!(
                        "presigned GET failed: {e}"
                    )));
                }
            }
        }
        Err(StorageError::Transport(
            "presigned GET exhausted retries".to_string(),
        ))
    }

    /// Executes enterprise full-text search via `GET /v2/search?q=...&projectId=...&limit=...`.
    ///
    /// Note: Zero-knowledge E2EE projects are strictly excluded from server-side search indexes.
    pub async fn search_server(
        &self,
        query: &str,
        project_id: Option<&str>,
        limit: Option<usize>,
    ) -> StorageResult<ModeBSearchResponse> {
        let mut url = Url::parse(&self.endpoint("/v2/search")).map_err(|e| {
            StorageError::InvalidConfig(format!("invalid Mode B search URL: {e}"))
        })?;
        {
            let mut pairs = url.query_pairs_mut();
            pairs.append_pair("q", query);
            if let Some(pid) = project_id.map(str::trim).filter(|s| !s.is_empty()) {
                pairs.append_pair("projectId", pid);
            }
            if let Some(lim) = limit {
                pairs.append_pair("limit", &lim.clamp(1, 200).to_string());
            }
        }

        let resp = self
            .http_client
            .get(url)
            .header(AUTHORIZATION, self.bearer_header())
            .send()
            .await
            .map_err(|e| StorageError::Transport(format!("GET /v2/search failed: {e}")))?;
        decode_json_response(resp, "GET /v2/search").await
    }

    /// Unwraps an Enterprise KMS project DEK via `POST /v2/kms/unwrap`.
    ///
    /// - When `key_version` is `Some(v)`, requests exact versioned `proj:<project_id>:v<v>`.
    /// - When `key_version` is `None`, requests the project's currently active KMS DEK.
    /// - Returns explicit [`StorageError::Auth`] containing `HTTP 403` / `SERVER_KMS_DENIED`
    ///   when the caller is revoked, lacks RBAC permissions, or targets a zero-knowledge E2EE project.
    pub async fn unwrap_project_dek(
        &self,
        project_id: &str,
        key_version: Option<u32>,
    ) -> StorageResult<UnwrappedProjectDek> {
        let pid = ProjectId::new(project_id)?;
        let req = match key_version {
            Some(ver) => {
                let key_id = format_versioned_key_id(&KeyScope::Project(pid.clone()), ver);
                KmsUnwrapRequestBody {
                    key_id: Some(key_id),
                    project_id: Some(pid),
                }
            }
            None => KmsUnwrapRequestBody {
                key_id: None,
                project_id: Some(pid),
            },
        };
        self.send_kms_unwrap(&req).await
    }

    /// Unwraps a specific versioned KMS `key_id` (e.g. from a `HUMAENC2` frame header) via
    /// `POST /v2/kms/unwrap`.
    pub async fn unwrap_key_by_id(&self, key_id: &str) -> StorageResult<UnwrappedProjectDek> {
        let trimmed = key_id.trim();
        if trimmed.is_empty() {
            return Err(StorageError::InvalidConfig(
                "KMS key_id cannot be empty".to_string(),
            ));
        }
        let req = KmsUnwrapRequestBody {
            key_id: Some(trimmed.to_string()),
            project_id: None,
        };
        self.send_kms_unwrap(&req).await
    }

    async fn send_kms_unwrap(
        &self,
        req: &KmsUnwrapRequestBody,
    ) -> StorageResult<UnwrappedProjectDek> {
        let resp = self
            .http_client
            .post(self.endpoint("/v2/kms/unwrap"))
            .header(AUTHORIZATION, self.bearer_header())
            .json(req)
            .send()
            .await
            .map_err(|e| StorageError::Transport(format!("POST /v2/kms/unwrap failed: {e}")))?;

        let decoded: KmsUnwrapResponseBody = decode_json_response(resp, "POST /v2/kms/unwrap").await?;
        let raw = BASE64_STANDARD.decode(&decoded.dek_b64).map_err(|e| {
            StorageError::Serialization(format!("invalid base64 dekB64 in KMS unwrap response: {e}"))
        })?;
        if raw.len() != 32 {
            return Err(StorageError::Serialization(format!(
                "invalid KMS DEK length: expected 32 bytes, got {}",
                raw.len()
            )));
        }
        let mut key = [0u8; 32];
        key.copy_from_slice(&raw);

        Ok(UnwrappedProjectDek {
            active_dek: ActiveDek {
                key_id: decoded.key_id,
                tier: decoded.enc_tier,
                key,
            },
            kek_ref: decoded.kek_ref,
            status: decoded.status,
        })
    }

    /// Fetches the canonical Zero-Knowledge E2EE wrapped [`VaultKeyMeta`] via
    /// `GET /v2/vault/key?scopeKey=...&projectId=...`.
    ///
    /// Returns ONLY wrapped key metadata (Argon2id salt + AES-GCM wrapped DEK), never a passphrase.
    pub async fn get_vault_key(
        &self,
        project_id: Option<&str>,
        scope_key: Option<&str>,
    ) -> StorageResult<ModeBVaultKeyGetResponse> {
        let mut url = Url::parse(&self.endpoint("/v2/vault/key")).map_err(|e| {
            StorageError::InvalidConfig(format!("invalid Mode B vault key URL: {e}"))
        })?;
        {
            let mut pairs = url.query_pairs_mut();
            if let Some(sk) = scope_key.map(str::trim).filter(|s| !s.is_empty()) {
                pairs.append_pair("scopeKey", sk);
            }
            if let Some(pid) = project_id.map(str::trim).filter(|s| !s.is_empty()) {
                pairs.append_pair("projectId", pid);
            }
        }

        let resp = self
            .http_client
            .get(url)
            .header(AUTHORIZATION, self.bearer_header())
            .send()
            .await
            .map_err(|e| StorageError::Transport(format!("GET /v2/vault/key failed: {e}")))?;
        decode_json_response(resp, "GET /v2/vault/key").await
    }

    /// Atomically registers a Zero-Knowledge E2EE wrapped [`VaultKeyMeta`] via `PUT /v2/vault/key`
    /// with first-writer-wins semantics, returning the canonical persisted [`VaultKeyMeta`].
    pub async fn put_or_get_vault_key(
        &self,
        project_id: Option<&str>,
        scope_key: &str,
        meta: &VaultKeyMeta,
    ) -> StorageResult<ModeBVaultKeyPutResponse> {
        let trimmed_scope = scope_key.trim();
        if trimmed_scope.is_empty() {
            return Err(StorageError::InvalidConfig(
                "vault key scope_key cannot be empty".to_string(),
            ));
        }
        let pid = project_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ProjectId::new)
            .transpose()?;

        let body = VaultKeyPutRequestBody {
            project_id: pid,
            scope_key: trimmed_scope.to_string(),
            vault_key: meta.clone(),
        };

        let resp = self
            .http_client
            .put(self.endpoint("/v2/vault/key"))
            .header(AUTHORIZATION, self.bearer_header())
            .json(&body)
            .send()
            .await
            .map_err(|e| StorageError::Transport(format!("PUT /v2/vault/key failed: {e}")))?;
        decode_json_response(resp, "PUT /v2/vault/key").await
    }

    /// Subscribes to live Server-Sent Events on `GET /v2/sync/stream`, returning a typed
    /// cancellable [`ModeBSseSubscription`] yielding [`ModeBSseEvent`] items.
    ///
    /// Fails fast with [`StorageError::Auth`] if the server rejects authentication or project RBAC
    /// (`401`/`403`) on initial connection.
    pub async fn subscribe_sse(
        &self,
        project_id: Option<&str>,
        after_seq: Option<u64>,
    ) -> StorageResult<ModeBSseSubscription> {
        let mut url = Url::parse(&self.endpoint("/v2/sync/stream")).map_err(|e| {
            StorageError::InvalidConfig(format!("invalid Mode B SSE stream URL: {e}"))
        })?;
        if let Some(pid) = project_id.map(str::trim).filter(|s| !s.is_empty()) {
            url.query_pairs_mut().append_pair("projectId", pid);
        }

        let mut req = self
            .sse_client
            .get(url)
            .header(AUTHORIZATION, self.bearer_header())
            .header(ACCEPT, "text/event-stream")
            .header(CACHE_CONTROL, "no-cache");
        if let Some(seq) = after_seq {
            req = req.header("Last-Event-ID", seq.to_string());
        }

        let resp = req
            .send()
            .await
            .map_err(|e| StorageError::Transport(format!("GET /v2/sync/stream failed: {e}")))?;
        if !resp.status().is_success() {
            return Err(map_server_http_error(resp, "GET /v2/sync/stream").await);
        }

        let (tx, rx) = mpsc::channel::<StorageResult<ModeBSseEvent>>(256);
        let (cancel_tx, mut cancel_rx) = watch::channel(false);

        let task = tokio::spawn(async move {
            let mut byte_stream = resp.bytes_stream();
            let mut parser = SseFrameParser::default();

            loop {
                tokio::select! {
                    changed = cancel_rx.changed() => {
                        if changed.is_err() || *cancel_rx.borrow() {
                            break;
                        }
                    }
                    maybe_chunk = byte_stream.next() => {
                        match maybe_chunk {
                            Some(Ok(bytes)) => {
                                let frames = parser.push_bytes(&bytes);
                                for frame in frames {
                                    let trimmed = frame.data.trim();
                                    if trimmed.is_empty() {
                                        continue;
                                    }
                                    match serde_json::from_str::<ModeBSseEvent>(trimmed) {
                                        Ok(ev) => {
                                            if let Some(min_seq) = after_seq {
                                                if ev.server_seq <= min_seq {
                                                    continue;
                                                }
                                            }
                                            if tx.send(Ok(ev)).await.is_err() {
                                                return;
                                            }
                                        }
                                        Err(e) => {
                                            let err = StorageError::Serialization(format!(
                                                "invalid SSE event JSON (event={:?}, id={:?}): {e}",
                                                frame.event, frame.id
                                            ));
                                            let _ = tx.send(Err(err)).await;
                                            return;
                                        }
                                    }
                                }
                            }
                            Some(Err(e)) => {
                                let _ = tx
                                    .send(Err(StorageError::Transport(format!(
                                        "SSE stream read error: {e}"
                                    ))))
                                    .await;
                                break;
                            }
                            None => break,
                        }
                    }
                }
            }
        });

        Ok(ModeBSseSubscription {
            rx,
            cancel_tx,
            task: Some(task),
        })
    }

    /// Resolves the active DEK for `project_id` when in [`CipherMode::EnterpriseKms`].
    async fn resolve_kms_encrypt_dek(&self, project_id: &str) -> StorageResult<Option<ActiveDek>> {
        match &self.config.cipher_mode {
            CipherMode::EnterpriseKms {
                key_version,
                key_provider_override: None,
            } => {
                let unwrapped = self.unwrap_project_dek(project_id, *key_version).await?;
                Ok(Some(unwrapped.into_active_dek()))
            }
            CipherMode::EnterpriseKms {
                key_provider_override: Some(provider),
                ..
            } => {
                let pid = ProjectId::new(project_id)?;
                let dek = provider
                    .active_dek(&KeyScope::Project(pid))
                    .await
                    .map_err(|e| StorageError::Auth(format!("failed obtaining KMS DEK: {e}")))?;
                Ok(Some(dek))
            }
            _ => Ok(None),
        }
    }

    /// Encodes a single CAS object (`.hpack` / `.hchk`) under the configured [`CipherMode`].
    pub async fn encode_cas_object(&self, cas_wire: &[u8]) -> StorageResult<Vec<u8>> {
        let kms_dek = self
            .resolve_kms_encrypt_dek(&self.config.project_id)
            .await?;
        self.codec
            .encode_cas_object(cas_wire, kms_dek.as_ref())
            .await
    }

    /// Decodes a downloaded CAS object (`.hpack` / `.hchk`) under the configured [`CipherMode`].
    pub async fn decode_cas_object(&self, remote_bytes: &[u8]) -> StorageResult<Vec<u8>> {
        self.codec
            .decode_cas_object_with_resolver(remote_bytes, |key_id| async move {
                let unwrapped = self.unwrap_key_by_id(&key_id).await?;
                Ok(unwrapped.into_active_dek())
            })
            .await
    }

    /// Decodes a downloaded CAS object using an ephemeral per-operation KMS DEK cache (dropped and
    /// zeroized when the enclosing pull/hydrate operation returns).
    async fn decode_cas_object_scoped(
        &self,
        remote_bytes: &[u8],
        ephemeral_kms_keys: &Mutex<HashMap<String, ActiveDek>>,
    ) -> StorageResult<Vec<u8>> {
        self.codec
            .decode_cas_object_with_resolver(remote_bytes, |key_id| async move {
                {
                    let guard = ephemeral_kms_keys.lock().await;
                    if let Some(dek) = guard.get(&key_id) {
                        return Ok(dek.clone());
                    }
                }
                let unwrapped = self.unwrap_key_by_id(&key_id).await?;
                let dek = unwrapped.into_active_dek();
                ephemeral_kms_keys
                    .lock()
                    .await
                    .insert(key_id, dek.clone());
                Ok(dek)
            })
            .await
    }

    /// Batch-presigns `PUT` URLs, uploads ONLY non-deduped objects directly to presigned URLs
    /// (encoded with [`ObjectCodec`] / `HUMAENC2`), and returns upload + dedup receipts.
    async fn presign_and_upload_objects(
        &self,
        project_id: &str,
        objects: Vec<(ModeBObjectKind, ContentHash, Vec<u8>)>,
    ) -> StorageResult<BatchUploadResult> {
        if objects.is_empty() {
            return Ok(BatchUploadResult::default());
        }

        // Deduplicate within the batch while preserving deterministic order.
        let mut unique: Vec<(ModeBObjectKind, ContentHash, Vec<u8>)> = Vec::with_capacity(objects.len());
        let mut seen: HashSet<(ModeBObjectKind, ContentHash)> = HashSet::new();
        for (kind, hash, cas_wire) in objects {
            if seen.insert((kind, hash.clone())) {
                unique.push((kind, hash, cas_wire));
            }
        }

        let mut payload_map: HashMap<(ModeBObjectKind, ContentHash), Vec<u8>> =
            HashMap::with_capacity(unique.len());
        let mut specs: Vec<ModeBPresignObjectSpec> = Vec::with_capacity(unique.len());
        for (kind, hash, cas_wire) in unique {
            specs.push(ModeBPresignObjectSpec {
                kind,
                hash: hash.clone(),
                size_bytes: Some(cas_wire.len() as u64),
            });
            payload_map.insert((kind, hash), cas_wire);
        }

        // Batch-presign in bounded chunks (256 objects per request).
        let mut all_presigned: Vec<ModeBPresignedObject> = Vec::with_capacity(specs.len());
        for chunk in specs.chunks(PRESIGN_BATCH_SIZE) {
            let resp = self
                .presign_objects_for_project(project_id, PresignOp::Put, chunk, None)
                .await?;
            all_presigned.extend(resp.items);
        }

        let mut to_upload: Vec<(ModeBPresignedObject, Vec<u8>)> = Vec::new();
        let mut server_deduped: Vec<(ModeBObjectKind, ContentHash, u64, String)> = Vec::new();

        for item in all_presigned {
            let cas_wire = payload_map
                .remove(&(item.kind, item.hash.clone()))
                .ok_or_else(|| {
                    StorageError::Other(format!(
                        "presign response contained unexpected object {}:{}",
                        item.kind.as_str(),
                        item.hash
                    ))
                })?;

            if item.already_present {
                server_deduped.push((
                    item.kind,
                    item.hash,
                    cas_wire.len() as u64,
                    item.object_key,
                ));
            } else {
                to_upload.push((item, cas_wire));
            }
        }

        // Only resolve KMS DEK if there is at least one object that actually needs encryption/upload.
        let kms_dek = if !to_upload.is_empty() {
            self.resolve_kms_encrypt_dek(project_id).await?
        } else {
            None
        };
        let kms_dek_arc = Arc::new(kms_dek);

        let uploaded_results: Vec<(ModeBObjectKind, ContentHash, u64, String)> =
            stream::iter(to_upload)
                .map(|(item, cas_wire)| {
                    let kms_dek_ref = Arc::clone(&kms_dek_arc);
                    async move {
                        let url = item.url.as_deref().ok_or_else(|| {
                            StorageError::Transport(format!(
                                "server omitted presigned PUT URL for missing object {}:{}",
                                item.kind.as_str(),
                                item.hash
                            ))
                        })?;
                        let encoded = self
                            .codec
                            .encode_cas_object(&cas_wire, kms_dek_ref.as_ref().as_ref())
                            .await?;
                        let wire_bytes = encoded.len() as u64;
                        self.upload_presigned_object(url, encoded).await?;
                        Ok::<(ModeBObjectKind, ContentHash, u64, String), StorageError>((
                            item.kind,
                            item.hash,
                            wire_bytes,
                            item.object_key,
                        ))
                    }
                })
                .buffer_unordered(self.concurrency)
                .try_collect()
                .await?;

        let wire_bytes_uploaded = uploaded_results.iter().map(|(_, _, sz, _)| *sz).sum();

        Ok(BatchUploadResult {
            uploaded: uploaded_results,
            server_deduped,
            wire_bytes_uploaded,
        })
    }

    /// Batch-presigns `GET` URLs and concurrently downloads + decodes + verifies CAS objects.
    async fn presign_and_download_objects(
        &self,
        project_id: &str,
        specs: Vec<(ModeBObjectKind, ContentHash)>,
    ) -> StorageResult<Vec<(ModeBObjectKind, ContentHash, Vec<u8>)>> {
        if specs.is_empty() {
            return Ok(Vec::new());
        }

        let mut unique: Vec<ModeBPresignObjectSpec> = Vec::with_capacity(specs.len());
        let mut seen: HashSet<(ModeBObjectKind, ContentHash)> = HashSet::new();
        for (kind, hash) in specs {
            if seen.insert((kind, hash.clone())) {
                unique.push(ModeBPresignObjectSpec {
                    kind,
                    hash,
                    size_bytes: None,
                });
            }
        }

        let mut presigned_items: Vec<ModeBPresignedObject> = Vec::with_capacity(unique.len());
        for chunk in unique.chunks(PRESIGN_BATCH_SIZE) {
            let resp = self
                .presign_objects_for_project(project_id, PresignOp::Get, chunk, None)
                .await?;
            presigned_items.extend(resp.items);
        }

        // Ephemeral per-operation KMS DEK cache (auto-zeroized when this function returns).
        let ephemeral_kms_keys = Arc::new(Mutex::new(HashMap::<String, ActiveDek>::new()));

        let downloaded: Vec<(ModeBObjectKind, ContentHash, Vec<u8>)> =
            stream::iter(presigned_items)
                .map(|item| {
                    let kms_cache = Arc::clone(&ephemeral_kms_keys);
                    async move {
                        let url = item.url.as_deref().ok_or_else(|| StorageError::NotFound {
                            key: format!("{}:{}", item.kind.as_str(), item.hash),
                        })?;
                        let remote_bytes = self.download_presigned_object(url).await?;
                        let cas_wire = self
                            .decode_cas_object_scoped(&remote_bytes, kms_cache.as_ref())
                            .await?;

                        // Verify cryptographic content hash before trusting remote bytes!
                        match item.kind {
                            ModeBObjectKind::Pack => {
                                let _ = decode_hpack1(&cas_wire, Some(&item.hash))?;
                            }
                            ModeBObjectKind::Chunk => {
                                let raw = decode_hchk1(&cas_wire)?;
                                let actual = hash_chunk(&raw);
                                if actual != item.hash {
                                    return Err(StorageError::Core(CoreError::CasCorrupt {
                                        expected: item.hash.to_string(),
                                        actual: actual.to_string(),
                                    }));
                                }
                            }
                        }

                        Ok::<(ModeBObjectKind, ContentHash, Vec<u8>), StorageError>((
                            item.kind, item.hash, cas_wire,
                        ))
                    }
                })
                .buffer_unordered(self.concurrency)
                .try_collect()
                .await?;

        Ok(downloaded)
    }
}

#[derive(Debug, Default)]
struct BatchUploadResult {
    uploaded: Vec<(ModeBObjectKind, ContentHash, u64, String)>,
    server_deduped: Vec<(ModeBObjectKind, ContentHash, u64, String)>,
    wire_bytes_uploaded: u64,
}

#[async_trait::async_trait]
impl SyncCatalog for ModeBServerCatalog {
    async fn push_events(&self, batch: PushBatch) -> StorageResult<PushAck> {
        if batch.events.is_empty() && batch.packs.is_empty() && batch.chunks.is_empty() {
            return Ok(PushAck {
                accepted_event_ids: Vec::new(),
                cursor_value: String::new(),
                server_seq: None,
                deduped_objects: 0,
            });
        }

        let target_project = infer_project_id_from_events(&batch.events)
            .unwrap_or_else(|| self.config.project_id.clone());

        let mut object_inputs: Vec<(ModeBObjectKind, ContentHash, Vec<u8>)> =
            Vec::with_capacity(batch.packs.len() + batch.chunks.len());
        for (hash, wire) in batch.packs {
            object_inputs.push((ModeBObjectKind::Pack, hash, wire));
        }
        for (hash, wire) in batch.chunks {
            object_inputs.push((ModeBObjectKind::Chunk, hash, wire));
        }

        let upload = self
            .presign_and_upload_objects(&target_project, object_inputs)
            .await?;

        let mut registered: Vec<ModeBRegisteredObject> =
            Vec::with_capacity(upload.uploaded.len() + upload.server_deduped.len());
        for (kind, hash, size_bytes, object_key) in upload.uploaded {
            registered.push(ModeBRegisteredObject {
                kind,
                hash,
                size_bytes,
                object_key: Some(object_key),
            });
        }
        for (kind, hash, size_bytes, object_key) in &upload.server_deduped {
            registered.push(ModeBRegisteredObject {
                kind: *kind,
                hash: hash.clone(),
                size_bytes: *size_bytes,
                object_key: Some(object_key.clone()),
            });
        }

        let writer_device_id = if batch.writer_device_id.trim().is_empty() {
            self.config.device_id.clone()
        } else {
            batch.writer_device_id
        };

        let req = ModeBPushRequest {
            writer_device_id,
            project_id: Some(ProjectId::new(&target_project)?),
            events: batch.events,
            objects: registered,
            enc_tier: self.config.cipher_mode.enc_tier(),
            searchable_turns: Vec::new(),
        };

        let mut ack = self.push_sync_request(&req).await?;
        ack.deduped_objects = ack.deduped_objects.max(upload.server_deduped.len());
        Ok(ack)
    }

    async fn pull_events(&self, cursor: &SyncCursorSet) -> StorageResult<PullBatch> {
        let project_id = self.config.project_id.as_str();
        let after_seq = cursor
            .server_project_cursors
            .get(project_id)
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        self.pull_events_page(Some(project_id), after_seq, Some(self.pull_page_limit))
            .await
    }

    async fn fetch_pack(&self, pack_hash: &str) -> StorageResult<Vec<u8>> {
        let expected = ContentHash::parse(pack_hash)?;
        let mut results = self
            .presign_and_download_objects(
                &self.config.project_id,
                vec![(ModeBObjectKind::Pack, expected)],
            )
            .await?;
        results
            .pop()
            .map(|(_, _, wire)| wire)
            .ok_or_else(|| StorageError::NotFound {
                key: format!("pack:{pack_hash}"),
            })
    }

    async fn fetch_chunks(&self, chunk_hashes: &[String]) -> StorageResult<Vec<(String, Vec<u8>)>> {
        if chunk_hashes.is_empty() {
            return Ok(Vec::new());
        }
        let mut specs = Vec::with_capacity(chunk_hashes.len());
        for raw in chunk_hashes {
            specs.push((ModeBObjectKind::Chunk, ContentHash::parse(raw)?));
        }
        let downloaded = self
            .presign_and_download_objects(&self.config.project_id, specs)
            .await?;
        Ok(downloaded
            .into_iter()
            .map(|(_, hash, wire)| (hash.to_string(), wire))
            .collect())
    }

    async fn compact_explicit(&self, _opts: CompactOptions) -> StorageResult<CompactReport> {
        Err(StorageError::Unsupported(
            "Mode B huma-server manages catalog compaction server-side".to_string(),
        ))
    }

    async fn gc_explicit(&self, _opts: GcOptions) -> StorageResult<GcReport> {
        Err(StorageError::Unsupported(
            "Mode B huma-server manages object garbage collection server-side".to_string(),
        ))
    }
}

// ---------------------------------------------------------------------------
// 6. ModeBSyncEngine & Sync Reports (Symmetric with ModeASyncEngine)
// ---------------------------------------------------------------------------

/// Detailed summary returned by [`ModeBSyncEngine::push_pending`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModeBPushReport {
    pub pushed_events: usize,
    pub uploaded_objects: usize,
    pub deduped_objects: usize,
    pub server_deduped_objects: usize,
    pub local_cached_objects: usize,
    pub wire_bytes_uploaded: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_seq: Option<u64>,
}

/// Detailed summary returned by [`ModeBSyncEngine::pull_remote`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModeBPullReport {
    pub pulled_events: usize,
    pub downloaded_objects: usize,
    pub packs_downloaded: usize,
    pub chunks_downloaded: usize,
    pub turns_indexed: usize,
    pub snapshots_indexed: usize,
    pub heads_advanced: usize,
    pub server_seq: u64,
    pub hydration_mode: HydrationMode,
    pub drift_warnings: Vec<HlcDriftWarning>,
}

/// Combined summary returned by [`ModeBSyncEngine::sync_once`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModeBSyncReport {
    pub pushed_events: usize,
    pub pulled_events: usize,
    pub uploaded_objects: usize,
    pub deduped_objects: usize,
    pub downloaded_objects: usize,
    pub server_seq: u64,
    pub wire_bytes_uploaded: u64,
    pub turns_indexed: usize,
    pub snapshots_indexed: usize,
    pub heads_advanced: usize,
}

/// High-level Mode B synchronization engine paralleling [`crate::mode_a::ModeASyncEngine`]
/// so Desktop (`engine.rs` / `sync_service.rs`) can drive Mode A and Mode B symmetrically.
#[derive(Debug, Clone)]
pub struct ModeBSyncEngine {
    catalog: Arc<ModeBServerCatalog>,
    remote_name: String,
    clock: Arc<HlcClock>,
    outbox_batch_limit: usize,
}

impl ModeBSyncEngine {
    /// Creates a new Mode B sync engine using the default remote tracking name (`"mode-b"`)
    /// and an [`HlcClock`] derived from `catalog.config().device_id`.
    pub fn new(catalog: Arc<ModeBServerCatalog>) -> Self {
        let clock = Arc::new(HlcClock::for_device(&catalog.config().device_id));
        Self {
            catalog,
            remote_name: DEFAULT_MODE_B_REMOTE_NAME.to_string(),
            clock,
            outbox_batch_limit: DEFAULT_OUTBOX_BATCH_LIMIT,
        }
    }

    /// Creates a Mode B sync engine tied to a named remote entry (matching `outbox_events`,
    /// `remote_objects`, and `sync_cursors` rows for `remote_name`).
    pub fn with_remote_name(
        catalog: Arc<ModeBServerCatalog>,
        remote_name: impl Into<String>,
    ) -> Self {
        let clock = Arc::new(HlcClock::for_device(&catalog.config().device_id));
        Self {
            catalog,
            remote_name: remote_name.into(),
            clock,
            outbox_batch_limit: DEFAULT_OUTBOX_BATCH_LIMIT,
        }
    }

    pub fn with_clock(mut self, clock: Arc<HlcClock>) -> Self {
        self.clock = clock;
        self
    }

    pub fn with_outbox_batch_limit(mut self, limit: usize) -> Self {
        self.outbox_batch_limit = limit.max(1);
        self
    }

    pub fn catalog(&self) -> &Arc<ModeBServerCatalog> {
        &self.catalog
    }

    pub fn remote_name(&self) -> &str {
        &self.remote_name
    }

    pub fn clock(&self) -> &HlcClock {
        self.clock.as_ref()
    }

    /// Reads pending `outbox_events` for `project_id`, collects referenced CAS objects
    /// (packs & chunks), calls `POST /v2/objects/presign` (`put`), uploads ONLY objects where
    /// `alreadyPresent == false` directly to the presigned URL (encoded with `ObjectCodec` /
    /// `HUMAENC2`), marks uploaded/deduped keys in `remote_objects`, then commits events via
    /// `POST /v2/sync/push` and clears pushed outbox rows.
    pub async fn push_pending(
        &self,
        db: &V2Database,
        cas: &LocalCasStore,
        project_id: &str,
    ) -> StorageResult<ModeBPushReport> {
        let pid = ProjectId::new(project_id)?;
        // Scan across all pending outbox rows so unpushed events from other projects
        // cannot starve `project_id`, then cap this batch at `self.outbox_batch_limit`.
        let pending = db.list_pending_outbox_events(&self.remote_name, false, usize::MAX)?;
        if pending.is_empty() {
            return Ok(ModeBPushReport::default());
        }

        let mut events: Vec<HwalEvent> = Vec::new();
        let mut pushed_outbox_ids: Vec<Uuid> = Vec::new();
        for rec in pending {
            let Some(ev) = outbox_record_to_hwal_event(&rec)? else {
                continue;
            };
            if event_matches_project(db, &ev, &pid)? {
                pushed_outbox_ids.push(rec.event_id);
                events.push(ev);
                if events.len() >= self.outbox_batch_limit {
                    break;
                }
            }
        }

        if events.is_empty() {
            return Ok(ModeBPushReport::default());
        }

        events.sort_by(|a, b| a.hlc.cmp(&b.hlc).then_with(|| a.event_id.cmp(&b.event_id)));

        // Collect all referenced pack & chunk hashes from HeadAdvance events.
        let mut needed_packs: Vec<ContentHash> = Vec::new();
        let mut seen_packs: HashSet<ContentHash> = HashSet::new();
        let mut needed_chunks: Vec<ContentHash> = Vec::new();
        let mut seen_chunks: HashSet<ContentHash> = HashSet::new();

        for ev in &events {
            if let HwalEventPayload::HeadAdvance {
                pack_hash,
                required_chunks,
                ..
            } = &ev.payload
            {
                if seen_packs.insert(pack_hash.clone()) {
                    needed_packs.push(pack_hash.clone());
                }
                for ch in required_chunks {
                    if seen_chunks.insert(ch.clone()) {
                        needed_chunks.push(ch.clone());
                    }
                }
            }
        }

        // Filter out objects already recorded in local `remote_objects` cache.
        let mut objects_for_presign: Vec<(ModeBObjectKind, ContentHash, Vec<u8>)> = Vec::new();
        let mut local_cached_objects = 0usize;

        for pack_hash in &needed_packs {
            if db.has_remote_object(&self.remote_name, "pack", pack_hash.as_str())? {
                local_cached_objects += 1;
                continue;
            }
            let Some(wire) = cas.read_pack_wire(pack_hash.as_str())? else {
                return Err(StorageError::NotFound {
                    key: format!("pack:{pack_hash}"),
                });
            };
            objects_for_presign.push((ModeBObjectKind::Pack, pack_hash.clone(), wire));
        }

        for chunk_hash in &needed_chunks {
            if db.has_remote_object(&self.remote_name, "chunk", chunk_hash.as_str())? {
                local_cached_objects += 1;
                continue;
            }
            // If a forked head carries forward a remote chunk not yet hydrated locally,
            // it already exists on the remote object store.
            if let Some(wire) = cas.read_chunk_wire(chunk_hash.as_str())? {
                objects_for_presign.push((ModeBObjectKind::Chunk, chunk_hash.clone(), wire));
            }
        }

        // Presign PUT + upload ONLY missing (`alreadyPresent == false`) objects directly to S3/R2/MinIO.
        let upload_res = self
            .catalog
            .presign_and_upload_objects(pid.as_str(), objects_for_presign)
            .await?;

        let uploaded_objects = upload_res.uploaded.len();
        let server_deduped_objects = upload_res.server_deduped.len();

        let mut registered_objects: Vec<ModeBRegisteredObject> =
            Vec::with_capacity(uploaded_objects + server_deduped_objects);
        for (kind, hash, size_bytes, object_key) in &upload_res.uploaded {
            registered_objects.push(ModeBRegisteredObject {
                kind: *kind,
                hash: hash.clone(),
                size_bytes: *size_bytes,
                object_key: Some(object_key.clone()),
            });
        }
        for (kind, hash, size_bytes, object_key) in &upload_res.server_deduped {
            registered_objects.push(ModeBRegisteredObject {
                kind: *kind,
                hash: hash.clone(),
                size_bytes: *size_bytes,
                object_key: Some(object_key.clone()),
            });
        }

        // Enterprise KMS only: extract sanitized turns for server-side global FTS search.
        // Zero-Knowledge E2EE projects NEVER send plaintext turns!
        let searchable_turns = if self
            .catalog
            .config()
            .cipher_mode
            .allows_server_search_indexing()
        {
            collect_searchable_turns_from_events(&events, cas)?
        } else {
            Vec::new()
        };

        let events_pushed = events.len();
        let push_req = ModeBPushRequest {
            writer_device_id: self.catalog.config().device_id.clone(),
            project_id: Some(pid.clone()),
            events,
            objects: registered_objects,
            enc_tier: self.catalog.config().cipher_mode.enc_tier(),
            searchable_turns,
        };

        let ack = self.catalog.push_sync_request(&push_req).await?;
        let now_iso = Utc::now().to_rfc3339();

        db.with_immediate_tx(|tx| {
            for (kind, hash, wire_bytes, _) in &upload_res.uploaded {
                tx.upsert_remote_object(&RemoteObjectRecord {
                    remote_name: self.remote_name.clone(),
                    object_kind: kind.as_str().to_string(),
                    object_hash: hash.to_string(),
                    wire_bytes: *wire_bytes,
                    synced_at: now_iso.clone(),
                })?;
            }
            for (kind, hash, wire_bytes, _) in &upload_res.server_deduped {
                tx.upsert_remote_object(&RemoteObjectRecord {
                    remote_name: self.remote_name.clone(),
                    object_kind: kind.as_str().to_string(),
                    object_hash: hash.to_string(),
                    wire_bytes: *wire_bytes,
                    synced_at: now_iso.clone(),
                })?;
            }

            // Advance `server_project` cursor ONLY when our commit is contiguous (`prev + 1 == seq`)
            // so we never skip unseen concurrent commits made by other devices between `prev` and `seq`!
            if let Some(new_seq) = ack.server_seq {
                let prev_seq = tx
                    .get_sync_cursor(&self.remote_name, "server_project", pid.as_str())?
                    .and_then(|c| c.cursor_value.parse::<u64>().ok())
                    .unwrap_or(0);
                if new_seq == prev_seq.saturating_add(1) {
                    tx.upsert_sync_cursor(&SyncCursorRecord {
                        remote_name: self.remote_name.clone(),
                        scope_type: "server_project".to_string(),
                        scope_key: pid.to_string(),
                        cursor_value: new_seq.to_string(),
                        updated_at: now_iso.clone(),
                    })?;
                }
            }

            tx.mark_outbox_events_uploaded(&pushed_outbox_ids, &self.remote_name, &now_iso)?;
            Ok(())
        })?;

        Ok(ModeBPushReport {
            pushed_events: events_pushed,
            uploaded_objects,
            deduped_objects: local_cached_objects + server_deduped_objects,
            server_deduped_objects,
            local_cached_objects,
            wire_bytes_uploaded: upload_res.wire_bytes_uploaded,
            server_seq: ack.server_seq,
        })
    }

    /// Pulls incremental events from `GET /v2/sync/pull` starting at the persisted `sync_cursors`
    /// watermark, fetches missing turn/snapshot `.hpack` payloads via presigned `GET` (respecting
    /// `HydrationMode::OnDemand` vs `Eager` for large native mirror chunks), replays events
    /// idempotently into `db`, and advances `sync_cursors`.
    pub async fn pull_remote(
        &self,
        db: &V2Database,
        cas: &LocalCasStore,
        project_id: &str,
    ) -> StorageResult<ModeBPullReport> {
        self.pull_remote_with_hydration(
            db,
            cas,
            project_id,
            self.catalog.config().hydration_mode,
        )
        .await
    }

    /// Same as [`Self::pull_remote`] with an explicit [`HydrationMode`] override.
    pub async fn pull_remote_with_hydration(
        &self,
        db: &V2Database,
        cas: &LocalCasStore,
        project_id: &str,
        hydration_mode: HydrationMode,
    ) -> StorageResult<ModeBPullReport> {
        let pid = ProjectId::new(project_id)?;
        let initial_seq = db
            .get_sync_cursor(&self.remote_name, "server_project", pid.as_str())?
            .and_then(|c| c.cursor_value.parse::<u64>().ok())
            .unwrap_or(0);

        let mut current_seq = initial_seq;
        let mut all_events: Vec<HwalEvent> = Vec::new();
        let mut seen_event_ids: HashSet<Uuid> = HashSet::new();

        loop {
            let page = self
                .catalog
                .pull_events_page(
                    Some(pid.as_str()),
                    current_seq,
                    Some(self.catalog.pull_page_limit()),
                )
                .await?;

            for ev in page.events {
                if seen_event_ids.insert(ev.event_id) {
                    all_events.push(ev);
                }
            }

            let next_seq = page
                .updated_cursors
                .server_project_cursors
                .get(pid.as_str())
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(current_seq);

            let progressed = next_seq > current_seq;
            current_seq = current_seq.max(next_seq);

            if !page.has_more || !progressed {
                break;
            }
        }

        let mut report = ModeBPullReport {
            pulled_events: all_events.len(),
            server_seq: current_seq,
            hydration_mode,
            ..ModeBPullReport::default()
        };

        if all_events.is_empty() {
            return Ok(report);
        }

        // Collect all referenced packs and chunks across pulled HeadAdvance events.
        let mut all_packs: BTreeSet<ContentHash> = BTreeSet::new();
        let mut all_chunks: BTreeSet<ContentHash> = BTreeSet::new();
        for ev in &all_events {
            if let HwalEventPayload::HeadAdvance {
                pack_hash,
                required_chunks,
                ..
            } = &ev.payload
            {
                all_packs.insert(pack_hash.clone());
                all_chunks.extend(required_chunks.iter().cloned());
            }
        }

        // 1. Always fetch missing `.hpack` batches via presigned GET so turns & snapshots index
        //    immediately into local SQLite + FTS5.
        let missing_packs: Vec<(ModeBObjectKind, ContentHash)> = all_packs
            .iter()
            .filter(|h| !cas.has_pack(h.as_str()))
            .map(|h| (ModeBObjectKind::Pack, h.clone()))
            .collect();

        let fetched_packs = self
            .catalog
            .presign_and_download_objects(pid.as_str(), missing_packs)
            .await?;

        let mut downloaded_pack_records: Vec<(String, u64)> =
            Vec::with_capacity(fetched_packs.len());
        for (_, pack_hash, cas_wire) in fetched_packs {
            let receipt = cas.put_pack_wire(pack_hash.as_str(), &cas_wire)?;
            downloaded_pack_records.push((pack_hash.to_string(), receipt.wire_bytes));
            report.packs_downloaded += 1;
            report.downloaded_objects += 1;
        }

        // 2. Respect HydrationMode: OnDemand (default, ADR-6) downloads ZERO mirror chunks;
        //    Eager downloads all missing chunks immediately.
        let mut downloaded_chunk_records: Vec<(ContentHash, u64, u64)> = Vec::new();
        if hydration_mode == HydrationMode::Eager {
            let missing_chunks: Vec<(ModeBObjectKind, ContentHash)> = all_chunks
                .iter()
                .filter(|h| !cas.has_chunk(h.as_str()))
                .map(|h| (ModeBObjectKind::Chunk, h.clone()))
                .collect();
            if !missing_chunks.is_empty() {
                let fetched_chunks = self
                    .catalog
                    .presign_and_download_objects(pid.as_str(), missing_chunks)
                    .await?;
                for (_, chunk_hash, cas_wire) in fetched_chunks {
                    let rec = cas.put_chunk_wire(chunk_hash.as_str(), &cas_wire)?;
                    downloaded_chunk_records.push((rec.chunk_hash, rec.raw_bytes, rec.wire_bytes));
                    report.chunks_downloaded += 1;
                    report.downloaded_objects += 1;
                }
            }
        }

        // 3. Apply events idempotently via FK-safe HWAL replay into V2Database.
        let apply_rep = replay_events_into_db(db, cas, &self.clock, all_events)?;
        report.turns_indexed = apply_rep.turns_indexed_from_packs;
        report.snapshots_indexed = apply_rep.snapshots_indexed_from_packs;
        report.heads_advanced = apply_rep.heads_advanced;
        report.drift_warnings = apply_rep.drift_warnings;

        // 4. Persist Eager chunk records, remote_objects dedup cache, and advanced server cursor.
        let now_iso = Utc::now().to_rfc3339();
        db.with_immediate_tx(|tx| {
            for (chunk_hash, raw_bytes, wire_bytes) in &downloaded_chunk_records {
                tx.upsert_local_chunk(&LocalChunkRecord {
                    chunk_hash: chunk_hash.clone(),
                    raw_bytes: *raw_bytes,
                    wire_bytes: *wire_bytes,
                    cached_locally: true,
                    last_accessed_at: now_iso.clone(),
                    created_at: now_iso.clone(),
                })?;
                tx.upsert_remote_object(&RemoteObjectRecord {
                    remote_name: self.remote_name.clone(),
                    object_kind: "chunk".to_string(),
                    object_hash: chunk_hash.to_string(),
                    wire_bytes: *wire_bytes,
                    synced_at: now_iso.clone(),
                })?;
            }

            for (pack_hash, wire_bytes) in &downloaded_pack_records {
                tx.upsert_remote_object(&RemoteObjectRecord {
                    remote_name: self.remote_name.clone(),
                    object_kind: "pack".to_string(),
                    object_hash: pack_hash.clone(),
                    wire_bytes: *wire_bytes,
                    synced_at: now_iso.clone(),
                })?;
            }

            for pack_hash in &all_packs {
                if !tx.has_remote_object(&self.remote_name, "pack", pack_hash.as_str())? {
                    tx.upsert_remote_object(&RemoteObjectRecord {
                        remote_name: self.remote_name.clone(),
                        object_kind: "pack".to_string(),
                        object_hash: pack_hash.to_string(),
                        wire_bytes: 0,
                        synced_at: now_iso.clone(),
                    })?;
                }
            }
            for chunk_hash in &all_chunks {
                if !tx.has_remote_object(&self.remote_name, "chunk", chunk_hash.as_str())? {
                    tx.upsert_remote_object(&RemoteObjectRecord {
                        remote_name: self.remote_name.clone(),
                        object_kind: "chunk".to_string(),
                        object_hash: chunk_hash.to_string(),
                        wire_bytes: 0,
                        synced_at: now_iso.clone(),
                    })?;
                }
            }

            tx.upsert_sync_cursor(&SyncCursorRecord {
                remote_name: self.remote_name.clone(),
                scope_type: "server_project".to_string(),
                scope_key: pid.to_string(),
                cursor_value: current_seq.to_string(),
                updated_at: now_iso.clone(),
            })?;

            Ok(())
        })?;

        Ok(report)
    }

    /// Lazily fetches missing native mirror / artifact chunks for `(session_id, head_id)` via
    /// presigned `GET` URLs into [`LocalCasStore`], verifies SHA-256 integrity, and marks
    /// `local_chunks.cached_locally = true` and `session_heads.native_mirror_hydrated = true`.
    pub async fn hydrate_head(
        &self,
        db: &V2Database,
        cas: &LocalCasStore,
        session_id: SessionId,
        head_id: &HeadId,
    ) -> StorageResult<HydrateHeadReport> {
        let mut head = db
            .get_head(session_id, head_id)?
            .ok_or_else(|| StorageError::NotFound {
                key: format!("{session_id}/{head_id}"),
            })?;

        let Some(ref snap_hash) = head.head_snapshot_hash else {
            return Ok(HydrateHeadReport {
                session_id,
                head_id: head_id.clone(),
                chunks_fetched: 0,
                chunks_already_local: 0,
                bytes_fetched: 0,
                native_mirror_hydrated: head.native_mirror_hydrated,
            });
        };

        let Some(snapshot) = db.get_snapshot(snap_hash)? else {
            return Err(StorageError::NotFound {
                key: format!("snapshot:{snap_hash}"),
            });
        };

        let project_id = db
            .get_session(session_id)?
            .map(|s| s.project_id.to_string())
            .unwrap_or_else(|| self.catalog.config().project_id.clone());

        let mut all_chunk_hashes: Vec<ContentHash> = Vec::new();
        let mut seen: HashSet<ContentHash> = HashSet::new();
        for art in &snapshot.artifacts {
            if art.dlp_status == DlpStatus::StrippedByPolicy {
                continue;
            }
            for ch in &art.chunk_hashes {
                if seen.insert(ch.clone()) {
                    all_chunk_hashes.push(ch.clone());
                }
            }
        }

        let mut missing_specs: Vec<(ModeBObjectKind, ContentHash)> = Vec::new();
        let mut chunks_already_local = 0usize;
        for ch in &all_chunk_hashes {
            if cas.has_chunk(ch.as_str()) {
                chunks_already_local += 1;
            } else {
                missing_specs.push((ModeBObjectKind::Chunk, ch.clone()));
            }
        }

        let mut bytes_fetched = 0u64;
        let mut persisted_chunks: Vec<(ContentHash, u64, u64)> = Vec::new();
        if !missing_specs.is_empty() {
            let fetched = self
                .catalog
                .presign_and_download_objects(&project_id, missing_specs)
                .await?;
            for (_, chunk_hash, cas_wire) in fetched {
                let rec = cas.put_chunk_wire(chunk_hash.as_str(), &cas_wire)?;
                bytes_fetched += rec.wire_bytes;
                persisted_chunks.push((rec.chunk_hash, rec.raw_bytes, rec.wire_bytes));
            }
        }

        let mut has_native_mirror = false;
        let mut all_mirrors_hydrated = true;
        for art in &snapshot.artifacts {
            if art.artifact_kind != ArtifactKind::NativeMirror
                || art.dlp_status == DlpStatus::StrippedByPolicy
            {
                continue;
            }
            has_native_mirror = true;
            if !art.chunk_hashes.iter().all(|c| cas.has_chunk(c.as_str())) {
                all_mirrors_hydrated = false;
            }
        }

        let native_mirror_hydrated = has_native_mirror && all_mirrors_hydrated;
        head.has_native_mirror = has_native_mirror;
        head.native_mirror_hydrated = native_mirror_hydrated;

        let now_iso = Utc::now().to_rfc3339();
        db.with_immediate_tx(|tx| {
            for (chunk_hash, raw_bytes, wire_bytes) in &persisted_chunks {
                tx.upsert_local_chunk(&LocalChunkRecord {
                    chunk_hash: chunk_hash.clone(),
                    raw_bytes: *raw_bytes,
                    wire_bytes: *wire_bytes,
                    cached_locally: true,
                    last_accessed_at: now_iso.clone(),
                    created_at: now_iso.clone(),
                })?;
                tx.upsert_remote_object(&RemoteObjectRecord {
                    remote_name: self.remote_name.clone(),
                    object_kind: "chunk".to_string(),
                    object_hash: chunk_hash.to_string(),
                    wire_bytes: *wire_bytes,
                    synced_at: now_iso.clone(),
                })?;
            }
            tx.upsert_head(&head)?;
            Ok(())
        })?;

        Ok(HydrateHeadReport {
            session_id,
            head_id: head_id.clone(),
            chunks_fetched: persisted_chunks.len(),
            chunks_already_local,
            bytes_fetched,
            native_mirror_hydrated,
        })
    }

    /// Runs a complete bidirectional Mode B sync cycle (`pull_remote` followed by `push_pending`)
    /// and returns a unified [`ModeBSyncReport`].
    pub async fn sync_once(
        &self,
        db: &V2Database,
        cas: &LocalCasStore,
        project_id: &str,
    ) -> StorageResult<ModeBSyncReport> {
        let pull = self.pull_remote(db, cas, project_id).await?;
        let push = self.push_pending(db, cas, project_id).await?;

        let server_seq = push
            .server_seq
            .map(|s| s.max(pull.server_seq))
            .unwrap_or(pull.server_seq);

        Ok(ModeBSyncReport {
            pushed_events: push.pushed_events,
            pulled_events: pull.pulled_events,
            uploaded_objects: push.uploaded_objects,
            deduped_objects: push.deduped_objects,
            downloaded_objects: pull.downloaded_objects,
            server_seq,
            wire_bytes_uploaded: push.wire_bytes_uploaded,
            turns_indexed: pull.turns_indexed,
            snapshots_indexed: pull.snapshots_indexed,
            heads_advanced: pull.heads_advanced,
        })
    }
}

// ---------------------------------------------------------------------------
// 7. Replay, Filtering & HTTP Error Helpers
// ---------------------------------------------------------------------------

/// Replays pulled Mode B [`HwalEvent`]s idempotently into `db` using `cas` for `.hpack`
/// turn/snapshot indexing, preserving FK order (`ProjectUpsert`/`SessionUpsert` -> `HeadAdvance`
/// grouped by originating device -> `TagDelta`).
pub fn replay_events_into_db(
    db: &V2Database,
    cas: &LocalCasStore,
    clock: &HlcClock,
    events: Vec<HwalEvent>,
) -> StorageResult<HwalApplyReport> {
    if events.is_empty() {
        return Ok(HwalApplyReport::default());
    }

    let mut meta_events = Vec::new();
    let mut head_events: Vec<(String, HwalEvent)> = Vec::new();
    let mut tag_events = Vec::new();

    for ev in events {
        match &ev.payload {
            HwalEventPayload::ProjectUpsert { .. } | HwalEventPayload::SessionUpsert { .. } => {
                meta_events.push(ev);
            }
            HwalEventPayload::HeadAdvance { head_id, .. } => {
                let writer = head_id
                    .parts()
                    .map(|(dev, _, _)| dev.to_string())
                    .unwrap_or_else(|| "remote".to_string());
                head_events.push((writer, ev));
            }
            HwalEventPayload::TagDelta { .. } => {
                tag_events.push(ev);
            }
        }
    }

    let mut segments: Vec<HwalSegment> = Vec::new();
    if !meta_events.is_empty() {
        segments.push(HwalSegment::new("mode-b-meta", meta_events)?);
    }

    let mut current_writer: Option<String> = None;
    let mut current_batch: Vec<HwalEvent> = Vec::new();
    for (writer, ev) in head_events {
        let same = current_writer.as_deref() == Some(writer.as_str());
        if !same && !current_batch.is_empty() {
            let w = current_writer.take().unwrap_or_else(|| "remote".to_string());
            segments.push(HwalSegment::new(w, std::mem::take(&mut current_batch))?);
        }
        if current_writer.is_none() {
            current_writer = Some(writer);
        }
        current_batch.push(ev);
    }
    if !current_batch.is_empty() {
        let w = current_writer.unwrap_or_else(|| "remote".to_string());
        segments.push(HwalSegment::new(w, current_batch)?);
    }

    if !tag_events.is_empty() {
        segments.push(HwalSegment::new("mode-b-tags", tag_events)?);
    }

    let mut combined = HwalApplyReport::default();
    for seg in &segments {
        let rep = apply_hwal_segment_with_cas(db, seg, clock, Some(cas))?;
        combined.events_processed += rep.events_processed;
        combined.projects_upserted += rep.projects_upserted;
        combined.sessions_upserted += rep.sessions_upserted;
        combined.heads_advanced += rep.heads_advanced;
        combined.tags_applied += rep.tags_applied;
        combined.turns_indexed_from_packs += rep.turns_indexed_from_packs;
        combined.snapshots_indexed_from_packs += rep.snapshots_indexed_from_packs;
        combined.drift_warnings.extend(rep.drift_warnings);
        combined.emitted_events.extend(rep.emitted_events);
    }

    Ok(combined)
}

fn infer_project_id_from_events(events: &[HwalEvent]) -> Option<String> {
    for ev in events {
        match &ev.payload {
            HwalEventPayload::ProjectUpsert { project_id, .. }
            | HwalEventPayload::SessionUpsert { project_id, .. }
            | HwalEventPayload::HeadAdvance { project_id, .. } => {
                return Some(project_id.to_string());
            }
            HwalEventPayload::TagDelta { .. } => {}
        }
    }
    None
}

fn event_matches_project(
    db: &V2Database,
    ev: &HwalEvent,
    target_project: &ProjectId,
) -> StorageResult<bool> {
    match &ev.payload {
        HwalEventPayload::ProjectUpsert { project_id, .. }
        | HwalEventPayload::SessionUpsert { project_id, .. }
        | HwalEventPayload::HeadAdvance { project_id, .. } => Ok(project_id == target_project),
        HwalEventPayload::TagDelta { session_id, .. } => Ok(db
            .get_session(*session_id)?
            .is_some_and(|s| &s.project_id == target_project)),
    }
}

fn collect_searchable_turns_from_events(
    events: &[HwalEvent],
    cas: &LocalCasStore,
) -> StorageResult<Vec<ModeBSearchableTurn>> {
    let mut seen_turns: HashSet<ContentHash> = HashSet::new();
    let mut out: Vec<ModeBSearchableTurn> = Vec::new();

    for ev in events {
        let HwalEventPayload::HeadAdvance {
            project_id,
            session_id,
            head_id,
            pack_hash,
            ..
        } = &ev.payload
        else {
            continue;
        };

        let Some(entries) = cas.read_pack(pack_hash.as_str())? else {
            continue;
        };
        for entry in entries {
            if entry.kind != PackEntryKind::TurnObject {
                continue;
            }
            let turn: TurnObject = serde_json::from_slice(&entry.payload)?;
            if !seen_turns.insert(turn.turn_hash.clone()) {
                continue;
            }
            out.push(ModeBSearchableTurn {
                project_id: project_id.clone(),
                session_id: *session_id,
                head_id: head_id.clone(),
                turn_hash: turn.turn_hash,
                role: turn.role,
                source_harness: turn.source_harness,
                content_text: turn.content,
                code_commit_sha: turn
                    .code_provenance
                    .as_ref()
                    .and_then(|p| p.commit_sha.clone()),
                code_branch: turn.code_provenance.as_ref().and_then(|p| p.branch.clone()),
                pr_url: turn.code_provenance.as_ref().and_then(|p| p.pr_url.clone()),
                created_at: turn.created_at,
                hlc: turn.hlc,
            });
        }
    }

    Ok(out)
}

async fn decode_json_response<T: serde::de::DeserializeOwned>(
    resp: Response,
    context: &str,
) -> StorageResult<T> {
    if !resp.status().is_success() {
        return Err(map_server_http_error(resp, context).await);
    }
    let body = resp.bytes().await.map_err(|e| {
        StorageError::Transport(format!("{context}: failed reading response body: {e}"))
    })?;
    serde_json::from_slice(&body).map_err(|e| {
        let snippet = sanitize_error_snippet(&String::from_utf8_lossy(&body));
        StorageError::Serialization(format!("{context}: invalid JSON response ({e}): {snippet}"))
    })
}

async fn map_server_http_error(resp: Response, context: &str) -> StorageError {
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();

    let detail = if let Ok(env) = serde_json::from_str::<ServerErrorEnvelope>(&body) {
        format!("{}: {}", env.error.code, env.error.message)
    } else {
        let snippet = sanitize_error_snippet(&body);
        if snippet.is_empty() {
            status
                .canonical_reason()
                .unwrap_or("unexpected HTTP error")
                .to_string()
        } else {
            snippet
        }
    };

    match status {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
            StorageError::Auth(format!("{context} HTTP {} {detail}", status.as_u16()))
        }
        StatusCode::NOT_FOUND => StorageError::NotFound {
            key: format!("{context} HTTP 404 {detail}"),
        },
        StatusCode::CONFLICT | StatusCode::PRECONDITION_FAILED => {
            StorageError::PreconditionFailed {
                key: format!("{context} HTTP {} {detail}", status.as_u16()),
            }
        }
        StatusCode::TOO_MANY_REQUESTS => {
            StorageError::QuotaOrRateLimit(format!("{context} HTTP 429 {detail}"))
        }
        StatusCode::BAD_REQUEST => {
            StorageError::InvalidConfig(format!("{context} HTTP 400 {detail}"))
        }
        _ => StorageError::Transport(format!("{context} HTTP {} {detail}", status.as_u16())),
    }
}

async fn map_presigned_http_error(resp: Response, method: &str, url: &str) -> StorageError {
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    let snippet = sanitize_error_snippet(&body);
    // Redact query string (contains SigV4 signature/credential) in any error logs/messages.
    let redacted_url = url.split('?').next().unwrap_or(url);

    match status {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => StorageError::Auth(format!(
            "presigned {method} {redacted_url} HTTP {}: {snippet}",
            status.as_u16()
        )),
        StatusCode::NOT_FOUND => StorageError::NotFound {
            key: redacted_url.to_string(),
        },
        StatusCode::PRECONDITION_FAILED => StorageError::PreconditionFailed {
            key: redacted_url.to_string(),
        },
        StatusCode::TOO_MANY_REQUESTS => StorageError::QuotaOrRateLimit(format!(
            "presigned {method} {redacted_url} HTTP 429: {snippet}"
        )),
        _ => StorageError::Transport(format!(
            "presigned {method} {redacted_url} HTTP {}: {snippet}",
            status.as_u16()
        )),
    }
}

// ---------------------------------------------------------------------------
// Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_mode_b_org_vault_scope_ignores_local_remote_name() {
        assert_eq!(mode_b_org_vault_scope_key("acme-corp"), "org:acme-corp");
        assert_eq!(
            mode_b_org_key_scope("acme-corp"),
            KeyScope::Vault("org:acme-corp".to_string())
        );
        assert_eq!(mode_b_org_vault_scope_key("  "), "org:default");
    }

    #[test]
    fn normalizes_mode_b_server_urls_and_validates_config() {
        assert_eq!(
            normalize_server_url("https://huma.corp.example/").unwrap(),
            "https://huma.corp.example"
        );
        assert_eq!(
            normalize_server_url("https://huma.corp.example/api///").unwrap(),
            "https://huma.corp.example/api"
        );
        assert_eq!(
            normalize_server_url("huma-server://127.0.0.1:8080/").unwrap(),
            "http://127.0.0.1:8080"
        );
        assert_eq!(
            normalize_server_url("huma-server://sync.acme.internal/").unwrap(),
            "https://sync.acme.internal"
        );
        assert!(normalize_server_url("s3://my-bucket").is_err());

        let cfg = ModeBConfig::new(
            "https://huma.corp.example/",
            "secret-token",
            "git-0123456789abcdef",
            "macbook-pro",
        )
        .with_org_id("acme")
        .with_hydration_mode(HydrationMode::OnDemand)
        .with_timeout_secs(45)
        .validated()
        .unwrap();

        assert_eq!(cfg.server_url, "https://huma.corp.example");
        assert_eq!(cfg.org_id.as_deref(), Some("acme"));
        assert_eq!(cfg.timeout_secs, 45);
        assert!(!format!("{cfg:?}").contains("secret-token"));
    }

    #[test]
    fn sse_frame_parser_handles_chunk_boundaries_comments_crlf_and_multiline_data() {
        let mut parser = SseFrameParser::default();

        // Comment-only ready frame + split UTF-8/CRLF event across 3 arbitrary byte chunks
        let c1 = b": ready\r\n\r\nid: 7\r\nevent: head_adv";
        let c2 = b"ance\r\ndata: {\"part\":1,\n";
        let c3 = b"data: \"msg\":\"\xE4\xB8\xAD\xE6\x96\x87\"}\n\n: keep-alive\n\n";

        assert!(parser.push_bytes(c1).is_empty());
        assert!(parser.push_bytes(c2).is_empty());
        let frames = parser.push_bytes(c3);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].id.as_deref(), Some("7"));
        assert_eq!(frames[0].event.as_deref(), Some("head_advance"));
        assert_eq!(frames[0].data, "{\"part\":1,\n\"msg\":\"中文\"}");
    }

    #[tokio::test]
    async fn object_codec_enforces_e2ee_and_plaintext_mismatch_guards() {
        let provider = Arc::new(
            PassphraseKeyProvider::with_config("mode-b-pass", Argon2Config::fast_for_tests())
                .unwrap(),
        );
        let scope = KeyScope::Project(ProjectId::new("git-e2ee000000000001").unwrap());
        let e2ee_codec = ObjectCodec::new(CipherMode::e2ee_passphrase(provider, scope));
        let plain_codec = ObjectCodec::new(CipherMode::Plaintext);

        let wire = b"HCHK1_fake_wire_payload";
        let encrypted = e2ee_codec.encode_cas_object(wire, None).await.unwrap();
        assert!(has_humaenc2_magic(&encrypted));

        // Plaintext client MUST refuse HUMAENC2 ciphertext
        let err = plain_codec
            .decode_cas_object_with_resolver(&encrypted, |_| async { unreachable!() })
            .await
            .unwrap_err();
        assert!(matches!(err, StorageError::Auth(_)));

        // Encrypted client MUST refuse plaintext bytes
        let err = e2ee_codec
            .decode_cas_object_with_resolver(wire, |_| async { unreachable!() })
            .await
            .unwrap_err();
        assert!(matches!(err, StorageError::Auth(_)));

        // E2EE round-trip succeeds cleanly
        let decoded = e2ee_codec
            .decode_cas_object_with_resolver(&encrypted, |_| async { unreachable!() })
            .await
            .unwrap();
        assert_eq!(decoded, wire);
    }
}
