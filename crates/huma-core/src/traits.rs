use crate::error::{CoreError, CoreResult};
use crate::ids::ContentHash;
use crate::model::{DlpStatus, EncTier, KeyScope};
use serde::{Deserialize, Serialize};
use std::fmt;
use zeroize::{Zeroize, ZeroizeOnDrop};

// ---------------------------------------------------------------------------
// Wire & Chunking Protocol Constants (PHASE1_SPEC.md §4.1 – §4.3)
// ---------------------------------------------------------------------------

/// Fixed FastCDC v2020 chunking parameters — NEVER change across versions.
pub const FASTCDC_MIN_SIZE: u32 = 65_536; // 64 KiB
pub const FASTCDC_AVG_SIZE: u32 = 262_144; // 256 KiB
pub const FASTCDC_MAX_SIZE: u32 = 1_048_576; // 1 MiB

/// Immutable pack batch format magic & version (`PHASE1_SPEC.md` §4.2).
pub const HPACK_MAGIC: &[u8; 6] = b"HPACK1";
pub const HPACK_VERSION: u8 = 0x01;
pub const HPACK_CODEC_RAW: u8 = 0x00;
pub const HPACK_CODEC_ZSTD: u8 = 0x01;

/// Dual-tier envelope encryption frame magic & version (`PHASE1_SPEC.md` §4.3).
pub const HUMAENC2_MAGIC: &[u8; 8] = b"HUMAENC2";
pub const HUMAENC2_VERSION: u8 = 0x02;
pub const HUMAENC2_CIPHER_AES_256_GCM: u8 = 0x01;
pub const HUMAENC2_COMP_NONE: u8 = 0x00;
pub const HUMAENC2_COMP_ZSTD: u8 = 0x01;

// ---------------------------------------------------------------------------
// 1. Pre-Ingestion Layered DLP Scanner Trait (PHASE1_SPEC.md §5.1)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DlpCustomRule {
    pub id: String,
    pub pattern: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DlpPolicy {
    pub enabled: bool,
    /// When `true`, matching a rule in canonical text blocks ingestion instead of redacting.
    pub block_on_text_match: bool,
    /// Action taken when a secret is detected inside an opaque native binary mirror (`.db`/`.pb`).
    pub binary_action: DlpBinaryAction,
    #[serde(default)]
    pub custom_rules: Vec<DlpCustomRule>,
    #[serde(default)]
    pub allowlisted_rule_ids: Vec<String>,
}

impl DlpPolicy {
    /// Enterprise default: redact text deterministically, strip binary mirrors containing secrets.
    pub fn enterprise_default() -> Self {
        Self {
            enabled: true,
            block_on_text_match: false,
            binary_action: DlpBinaryAction::StripMirror,
            custom_rules: Vec::new(),
            allowlisted_rule_ids: Vec::new(),
        }
    }

    /// Personal E2EE bucket default: redact text deterministically, warn on binary mirrors.
    pub fn personal_e2ee_default() -> Self {
        Self {
            enabled: true,
            block_on_text_match: false,
            binary_action: DlpBinaryAction::AllowWithWarning,
            custom_rules: Vec::new(),
            allowlisted_rule_ids: Vec::new(),
        }
    }

    pub fn disabled() -> Self {
        Self {
            enabled: false,
            block_on_text_match: false,
            binary_action: DlpBinaryAction::AllowWithWarning,
            custom_rules: Vec::new(),
            allowlisted_rule_ids: Vec::new(),
        }
    }
}

impl Default for DlpPolicy {
    fn default() -> Self {
        Self::enterprise_default()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DlpFinding {
    pub rule_id: String,
    pub match_count: u32,
    /// First 8 lowercase hex chars of SHA-256 of the matched secret (raw secret is NEVER stored).
    pub sample_hash8: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DlpTextResult {
    pub sanitized: String,
    pub findings: Vec<DlpFinding>,
    pub redaction_count: u32,
    pub blocked: bool,
    pub status: DlpStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DlpBinaryAction {
    /// Personal private E2EE bucket configured to allow with warning.
    AllowWithWarning,
    /// Enterprise default: strip native mirror and upload sanitized canonical turns only.
    StripMirror,
    /// Strict compliance policy: block session upload entirely.
    BlockSession,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum DlpBinaryVerdict {
    Clean,
    Matched {
        findings: Vec<DlpFinding>,
        recommended_action: DlpBinaryAction,
    },
}

/// Pre-ingestion layered DLP scanner and sanitizer (`PHASE1_SPEC.md` §5.1).
pub trait DlpScanner: Send + Sync {
    /// Deterministically sanitizes structured Turn / text Artifact content before hashing.
    fn sanitize_text(&self, text: &str, policy: &DlpPolicy) -> DlpTextResult;

    /// Performs read-only inspection on opaque native binary mirrors (`.db` / `.pb`),
    /// NEVER mutating bytes in-place.
    fn inspect_binary(&self, bytes: &[u8], policy: &DlpPolicy) -> DlpBinaryVerdict;
}

// ---------------------------------------------------------------------------
// 2. Dual-Tier HUMAENC2 KeyProvider Trait (PHASE1_SPEC.md §5.1)
// ---------------------------------------------------------------------------

/// Active 256-bit Data Encryption Key returned by [`KeyProvider`].
/// Automatically zeroizes raw key material on drop and redacts it in `Debug` output.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct ActiveDek {
    pub key_id: String,
    #[zeroize(skip)]
    pub tier: EncTier,
    pub key: [u8; 32],
}

impl fmt::Debug for ActiveDek {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ActiveDek")
            .field("key_id", &self.key_id)
            .field("tier", &self.tier)
            .field("key", &"<redacted 32B>")
            .finish()
    }
}

/// Unified key provider for Zero-Knowledge E2EE (passphrase / X25519) and Enterprise KMS.
#[async_trait::async_trait]
pub trait KeyProvider: Send + Sync {
    async fn active_dek(&self, scope: &KeyScope) -> CoreResult<ActiveDek>;
    async fn resolve_dek(&self, key_id: &str) -> CoreResult<[u8; 32]>;
    async fn rotate_dek(&self, scope: &KeyScope) -> CoreResult<ActiveDek>;
}

// ---------------------------------------------------------------------------
// 3. Content-Addressed Storage Trait (FastCDC Chunk + HPACK1, §5.1)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChunkedBlobReceipt {
    /// Raw unchunked payload SHA-256.
    pub content_sha256: ContentHash,
    pub total_raw_bytes: u64,
    pub total_wire_bytes: u64,
    /// Ordered list of domain-separated FastCDC chunk hashes.
    pub chunk_hashes: Vec<ContentHash>,
    /// Number of brand-new chunks written (chunks already present are deduplicated).
    pub new_chunks_written: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum PackEntryKind {
    TurnObject = 0x01,
    SnapshotObject = 0x02,
    SynthesizeNote = 0x03,
}

impl PackEntryKind {
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    pub fn from_u8(v: u8) -> CoreResult<Self> {
        match v {
            0x01 => Ok(Self::TurnObject),
            0x02 => Ok(Self::SnapshotObject),
            0x03 => Ok(Self::SynthesizeNote),
            other => Err(CoreError::Serialization(format!(
                "unknown HPACK1 record kind: 0x{other:02x}"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackEntry {
    pub kind: PackEntryKind,
    pub record_hash: ContentHash,
    /// UTF-8 Canonical JSON bytes of the record.
    pub payload: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackReceipt {
    pub pack_hash: ContentHash,
    pub entry_count: u32,
    pub raw_bytes: u64,
    pub wire_bytes: u64,
}

/// Content-addressed local storage abstraction (`PHASE1_SPEC.md` §5.1).
pub trait CasStore: Send + Sync {
    fn put_blob_chunked(&self, raw: &[u8]) -> CoreResult<ChunkedBlobReceipt>;
    /// Convenience alias for [`CasStore::put_blob_chunked`] (content-deduplicated blob store).
    fn store_blob(&self, raw: &[u8]) -> CoreResult<ChunkedBlobReceipt> {
        self.put_blob_chunked(raw)
    }
    fn read_blob_from_chunks(&self, chunk_hashes: &[String]) -> CoreResult<Option<Vec<u8>>>;
    fn has_chunk(&self, chunk_hash: &str) -> bool;
    fn write_pack(&self, entries: &[PackEntry]) -> CoreResult<PackReceipt>;
    fn read_pack(&self, pack_hash: &str) -> CoreResult<Option<Vec<PackEntry>>>;
}
