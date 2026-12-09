//! Wire DTOs and binary CAS batch framing for Huma Tailscale Peer-to-Peer Sync.

use crate::{StorageError, StorageResult};
use huma_core::ids::ContentHash;
use huma_core::model::HwalEvent;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

pub const PEER_PROTOCOL_VERSION: u32 = 1;
pub const DEFAULT_TAILSCALE_MESH_PORT: u16 = 24862;
pub const INTERNAL_TOKEN_HEADER: &str = "x-huma-internal-token";
pub const VERIFIED_NODE_ID_HEADER: &str = "x-huma-ts-node-id";
pub const VERIFIED_HOST_HEADER: &str = "x-huma-ts-host";
pub const VERIFIED_IP_HEADER: &str = "x-huma-ts-ip";
pub const VERIFIED_LOGIN_HEADER: &str = "x-huma-ts-login";

/// Magic bytes for binary CAS batch payloads (`POST /v1/huma/cas/batch`).
pub const CAS_BATCH_MAGIC: &[u8; 6] = b"HCBAT1";
const CAS_BATCH_MAX_ITEMS: usize = 2048;
const CAS_BATCH_MAX_ITEM_BYTES: usize = 32 * 1024 * 1024;
const CAS_BATCH_MAX_TOTAL_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CasItemKind {
    Pack = 1,
    Chunk = 2,
}

impl CasItemKind {
    fn from_byte(b: u8) -> StorageResult<Self> {
        match b {
            1 => Ok(Self::Pack),
            2 => Ok(Self::Chunk),
            other => Err(StorageError::Serialization(format!(
                "invalid CAS batch item kind byte: {other}"
            ))),
        }
    }
}

/// Discovery handshake returned by `GET /v1/huma/hello`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerHelloResponse {
    pub protocol_version: u32,
    pub device_id: String,
    pub device_name: String,
    pub huma_version: String,
    pub session_count: u64,
    pub head_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_hlc: Option<String>,
}

/// Incremental delta manifest returned by `GET /v1/huma/sync/delta?after_hlc=...`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerDeltaResponse {
    pub protocol_version: u32,
    pub writer_device_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_latest_hlc: Option<String>,
    pub events: Vec<HwalEvent>,
    /// Pack hashes referenced directly by `events` (`HeadAdvance.pack_hash`).
    pub pack_hashes: Vec<ContentHash>,
    /// Additional historical `.hpack` batches referenced by `turns` (survives local coalescing).
    #[serde(default)]
    pub extra_pack_hashes: Vec<ContentHash>,
    /// Lightweight text-blob & user/context artifact chunks fetched eagerly for instant FTS5.
    #[serde(default)]
    pub eager_chunks: Vec<ContentHash>,
    /// Heavy native binary mirror chunks (`.db` / `.pb`) fetched lazily under `OnDemand`.
    #[serde(default)]
    pub mirror_chunks: Vec<ContentHash>,
}

/// Request body for `POST /v1/huma/cas/batch`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CasBatchRequest {
    #[serde(default)]
    pub packs: Vec<ContentHash>,
    #[serde(default)]
    pub chunks: Vec<ContentHash>,
}

/// Verified identity forwarded by `huma-tsnet` after Tailscale `WhoIs` verification.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifiedPeerContext {
    pub node_id: String,
    pub hostname: String,
    pub ip: String,
    pub login_name: String,
}

/// Lightweight bidirectional sync trigger sent via `POST /v1/huma/sync/nudge`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerNudgeRequest {
    pub device_id: String,
    pub device_name: String,
    pub mesh_port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_hlc: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerNudgeResponse {
    pub accepted: bool,
}

/// Live progress snapshot emitted during peer sync.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerSyncProgress {
    pub peer_id: String,
    pub peer_name: String,
    /// One of `"fetching-delta"`, `"downloading-cas"`, `"applying"`, `"nudging"`.
    pub stage: String,
    pub completed_objects: usize,
    pub total_objects: usize,
    pub downloaded_bytes: u64,
    pub pulled_events: usize,
    pub pulled_sessions: usize,
    pub pulled_turns: usize,
}

pub type PeerSyncProgressCallback = Arc<dyn Fn(PeerSyncProgress) + Send + Sync>;

/// Outcome returned after syncing with a Tailscale Huma peer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerSyncReport {
    pub peer_id: String,
    pub peer_name: String,
    pub peer_device_id: String,
    pub pulled_events: usize,
    pub pulled_sessions: usize,
    pub pulled_turns: usize,
    pub downloaded_packs: usize,
    pub downloaded_chunks: usize,
    pub downloaded_bytes: u64,
    pub nudged_peer: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_latest_hlc: Option<String>,
}

/// Single CAS item carried inside an `HCBAT1` binary batch response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CasBatchItem {
    pub kind: CasItemKind,
    pub hash: ContentHash,
    pub wire_bytes: Vec<u8>,
}

/// Encodes CAS objects into a compact framed binary buffer (`HCBAT1`).
///
/// Format:
/// - `6 bytes`: magic `b"HCBAT1"`
/// - `4 bytes`: item count (u32 BE)
/// - Per item:
///   - `1 byte`: kind (`1 = Pack`, `2 = Chunk`)
///   - `32 bytes`: raw SHA-256 hash bytes
///   - `4 bytes`: payload length (u32 BE)
///   - `N bytes`: immutable wire payload (`HPACK1` or `HCHK1`)
pub fn encode_cas_batch_frames(items: &[CasBatchItem]) -> StorageResult<Vec<u8>> {
    if items.len() > CAS_BATCH_MAX_ITEMS {
        return Err(StorageError::InvalidConfig(format!(
            "CAS batch exceeds max item count ({CAS_BATCH_MAX_ITEMS})"
        )));
    }
    let mut total_size = CAS_BATCH_MAGIC.len() + 4;
    for item in items {
        if item.wire_bytes.len() > CAS_BATCH_MAX_ITEM_BYTES {
            return Err(StorageError::InvalidConfig(format!(
                "CAS item {} exceeds max single-item size",
                item.hash
            )));
        }
        total_size = total_size
            .checked_add(1 + 32 + 4 + item.wire_bytes.len())
            .ok_or_else(|| StorageError::InvalidConfig("CAS batch size overflow".to_string()))?;
    }
    if total_size > CAS_BATCH_MAX_TOTAL_BYTES {
        return Err(StorageError::InvalidConfig(format!(
            "CAS batch exceeds max total payload size ({CAS_BATCH_MAX_TOTAL_BYTES} bytes)"
        )));
    }

    let mut out = Vec::with_capacity(total_size);
    out.extend_from_slice(CAS_BATCH_MAGIC);
    out.extend_from_slice(&(items.len() as u32).to_be_bytes());

    for item in items {
        let hash_bytes = hex::decode(item.hash.as_str()).map_err(|e| {
            StorageError::Serialization(format!("invalid ContentHash '{}': {e}", item.hash))
        })?;
        if hash_bytes.len() != 32 {
            return Err(StorageError::Serialization(format!(
                "unexpected hash byte len for '{}'",
                item.hash
            )));
        }
        out.push(item.kind as u8);
        out.extend_from_slice(&hash_bytes);
        out.extend_from_slice(&(item.wire_bytes.len() as u32).to_be_bytes());
        out.extend_from_slice(&item.wire_bytes);
    }

    Ok(out)
}

/// Decodes a binary `HCBAT1` payload back into verified-length [`CasBatchItem`] entries.
pub fn decode_cas_batch_frames(bytes: &[u8]) -> StorageResult<Vec<CasBatchItem>> {
    if bytes.len() < CAS_BATCH_MAGIC.len() + 4 {
        return Err(StorageError::Serialization(
            "CAS batch payload too short".to_string(),
        ));
    }
    if &bytes[..CAS_BATCH_MAGIC.len()] != CAS_BATCH_MAGIC {
        return Err(StorageError::Serialization(
            "invalid CAS batch magic header".to_string(),
        ));
    }
    if bytes.len() > CAS_BATCH_MAX_TOTAL_BYTES {
        return Err(StorageError::Serialization(
            "CAS batch payload exceeds safety cap".to_string(),
        ));
    }

    let count = u32::from_be_bytes(
        bytes[6..10]
            .try_into()
            .map_err(|_| StorageError::Serialization("truncated item count".to_string()))?,
    ) as usize;
    if count > CAS_BATCH_MAX_ITEMS {
        return Err(StorageError::Serialization(format!(
            "CAS batch item count {count} exceeds limit {CAS_BATCH_MAX_ITEMS}"
        )));
    }

    let mut offset = 10usize;
    let mut items = Vec::with_capacity(count);
    for _ in 0..count {
        if offset + 1 + 32 + 4 > bytes.len() {
            return Err(StorageError::Serialization(
                "truncated CAS batch item header".to_string(),
            ));
        }
        let kind = CasItemKind::from_byte(bytes[offset])?;
        offset += 1;

        let mut hash_raw = [0u8; 32];
        hash_raw.copy_from_slice(&bytes[offset..offset + 32]);
        let hash = ContentHash::from_bytes(hash_raw);
        offset += 32;

        let payload_len = u32::from_be_bytes(
            bytes[offset..offset + 4]
                .try_into()
                .map_err(|_| StorageError::Serialization("truncated payload len".to_string()))?,
        ) as usize;
        offset += 4;

        if payload_len > CAS_BATCH_MAX_ITEM_BYTES || offset + payload_len > bytes.len() {
            return Err(StorageError::Serialization(
                "truncated or oversized CAS batch item payload".to_string(),
            ));
        }
        let wire_bytes = bytes[offset..offset + payload_len].to_vec();
        offset += payload_len;

        items.push(CasBatchItem {
            kind,
            hash,
            wire_bytes,
        });
    }

    if offset != bytes.len() {
        return Err(StorageError::Serialization(
            "trailing unread bytes in CAS batch payload".to_string(),
        ));
    }

    Ok(items)
}

/// Stable virtual remote name stored in `sync_cursors` & `remote_objects` for a Tailscale peer.
pub fn tailscale_peer_remote_name(peer_device_id: &str) -> String {
    format!("ts:{}", peer_device_id.trim())
}
