//! Mode A remote object key layout & manifest/cursor/epoch wire schemas
//! (`ARCHITECTURE_V2.md` §5.2).
//!
//! Layout:
//! - `v2/vault.json`
//! - `v2/objects/packs/<hash[0..2]>/<hash>.hpack`
//! - `v2/objects/chunks/<hash[0..2]>/<hash>.hchk`
//! - `v2/packfiles/<deviceId>/<class>-<hlc34>-<hash16>.hpak`
//! - `v2/packfiles/l1/<class>-l1-<hlc34>-<hash16>.hpak`
//! - `v2/writers/<deviceId>/wal/<hlc_max>-<uuid>.hwal`
//! - `v2/writers/<deviceId>/cursor.json`
//! - `v2/epochs/<epoch_seq:016x>-<hlc_max>-<sha8>.hepoch`

use crate::{StorageError, StorageResult};
use huma_core::hlc::{Hlc, HLC_ENCODED_LEN};
use huma_core::ids::ContentHash;
use huma_core::model::{EncTier, HwalEvent, VaultKeyMeta};
use huma_core::packfile::{PackClass, PackObjectLoc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::str::FromStr;
use uuid::Uuid;

pub const VAULT_PROTOCOL_VERSION: u32 = 2;
pub const HEPOCH_FORMAT_V1: &str = "HEPOCH1";

pub const VAULT_MANIFEST_KEY: &str = "v2/vault.json";
pub const PACKS_PREFIX: &str = "v2/objects/packs/";
pub const CHUNKS_PREFIX: &str = "v2/objects/chunks/";
pub const PACKFILES_PREFIX: &str = "v2/packfiles/";
pub const WRITERS_PREFIX: &str = "v2/writers/";
pub const EPOCHS_PREFIX: &str = "v2/epochs/";

/// Remote vault metadata stored at `v2/vault.json` (`ARCHITECTURE_V2.md` §5.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VaultManifest {
    pub protocol_version: u32,
    pub encrypted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enc_tier: Option<EncTier>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_hint: Option<String>,
    /// Wrapped DEK metadata records (never plaintext keys) so authorized peers can unwrap DEKs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub vault_keys: Vec<VaultKeyMeta>,
    pub created_at: String,
}

/// Per-writer monotonic WAL watermark pointer stored at `v2/writers/<deviceId>/cursor.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WriterCursor {
    pub writer_device_id: String,
    pub latest_wal: String,
    pub latest_hlc: Hlc,
    pub updated_at: String,
}

/// Immutable compacted baseline stored at `v2/epochs/<epoch_seq:016x>-<hlc_max>-<sha8>.hepoch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EpochDocument {
    pub format: String,
    pub epoch_seq: u64,
    pub hlc_max: Hlc,
    pub created_at: String,
    /// Per-writer WAL filename watermark fully incorporated into this epoch.
    #[serde(default)]
    pub writer_watermarks: BTreeMap<String, String>,
    /// Optional map preserving the originating `writer_device_id` for each compacted event ID.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub event_writers: BTreeMap<Uuid, String>,
    pub events: Vec<HwalEvent>,
    /// Live `HPAK1` packfile object locators carried forward (and L0->L1 compacted) into this epoch.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub object_locations: Vec<PackObjectLoc>,
}

/// Alias for [`EpochDocument`] matching Plan C terminology.
pub type EpochSnapshot = EpochDocument;

/// Parsed components of an `HPAK1` packfile key under `v2/packfiles/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedPackfileKey {
    pub writer_device_id: String,
    pub filename: String,
    pub pack_class: PackClass,
    pub is_l1: bool,
    pub hlc_max: Hlc,
    pub hash16: String,
}

/// Parsed components of a writer WAL segment key `v2/writers/<deviceId>/wal/<hlc_max>-<uuid>.hwal`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedWalKey {
    pub writer_device_id: String,
    pub filename: String,
    pub hlc_max: Hlc,
    pub segment_uuid: Uuid,
}

/// Parsed components of an epoch key `v2/epochs/<epoch_seq:016x>-<hlc_max>-<sha8>.hepoch`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedEpochKey {
    pub filename: String,
    pub epoch_seq: u64,
    pub hlc_max: Hlc,
    pub sha8: String,
}

/// Validates a writer `device_id` so writer paths remain strictly partitioned and traversal-safe.
pub fn validate_writer_device_id(device_id: &str) -> StorageResult<&str> {
    let trimmed = device_id.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(StorageError::InvalidConfig(format!(
            "invalid writer device_id '{device_id}'"
        )));
    }
    Ok(trimmed)
}

pub fn pack_key(pack_hash: &ContentHash) -> String {
    format!("{PACKS_PREFIX}{}/{}.hpack", pack_hash.prefix2(), pack_hash.as_str())
}

pub fn chunk_key(chunk_hash: &ContentHash) -> String {
    format!("{CHUNKS_PREFIX}{}/{}.hchk", chunk_hash.prefix2(), chunk_hash.as_str())
}

pub fn parse_pack_key(key: &str) -> Option<ContentHash> {
    let rest = key.strip_prefix(PACKS_PREFIX)?;
    let (prefix2, file) = rest.split_once('/')?;
    let hash_str = file.strip_suffix(".hpack")?;
    let hash = ContentHash::parse(hash_str).ok()?;
    (hash.prefix2() == prefix2).then_some(hash)
}

pub fn parse_chunk_key(key: &str) -> Option<ContentHash> {
    let rest = key.strip_prefix(CHUNKS_PREFIX)?;
    let (prefix2, file) = rest.split_once('/')?;
    let hash_str = file.strip_suffix(".hchk")?;
    let hash = ContentHash::parse(hash_str).ok()?;
    (hash.prefix2() == prefix2).then_some(hash)
}

fn extract_hash16(hash_hex: &str) -> StorageResult<String> {
    let trimmed = hash_hex.trim().to_ascii_lowercase();
    if trimmed.len() < 16 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(StorageError::InvalidConfig(format!(
            "invalid packfile hash_hex '{hash_hex}': expected at least 16 hex characters"
        )));
    }
    Ok(trimmed[..16].to_string())
}

/// Builds an immutable writer-owned L0 `HPAK1` packfile key:
/// `v2/packfiles/<writerDeviceId>/<class>-<hlc34>-<hash16>.hpak`.
pub fn packfile_key(
    writer_device_id: &str,
    class: PackClass,
    hlc_max: Hlc,
    hash_hex: &str,
) -> StorageResult<String> {
    let dev = validate_writer_device_id(writer_device_id)?;
    let hash16 = extract_hash16(hash_hex)?;
    Ok(format!(
        "{PACKFILES_PREFIX}{dev}/{}-{}-{hash16}.hpak",
        class.as_str(),
        hlc_max.encode()
    ))
}

/// Builds an immutable LSM L1 compacted `HPAK1` packfile key:
/// `v2/packfiles/l1/<class>-l1-<hlc34>-<hash16>.hpak`.
pub fn l1_packfile_key(class: PackClass, hlc_max: Hlc, hash_hex: &str) -> StorageResult<String> {
    let hash16 = extract_hash16(hash_hex)?;
    Ok(format!(
        "{PACKFILES_PREFIX}l1/{}-l1-{}-{hash16}.hpak",
        class.as_str(),
        hlc_max.encode()
    ))
}

/// Parses an `HPAK1` packfile key (either writer L0 or compacted L1) under `v2/packfiles/`.
pub fn parse_packfile_key(key: &str) -> Option<ParsedPackfileKey> {
    let rest = key.strip_prefix(PACKFILES_PREFIX)?;
    let (dev, filename) = rest.split_once('/')?;
    if validate_writer_device_id(dev).is_err() || filename.contains('/') {
        return None;
    }
    let stem = filename.strip_suffix(".hpak")?;
    let (pack_class, is_l1, tail) = if let Some(t) = stem.strip_prefix("text-l1-") {
        (PackClass::Text, true, t)
    } else if let Some(t) = stem.strip_prefix("mirror-l1-") {
        (PackClass::Mirror, true, t)
    } else if let Some(t) = stem.strip_prefix("text-") {
        (PackClass::Text, false, t)
    } else if let Some(t) = stem.strip_prefix("mirror-") {
        (PackClass::Mirror, false, t)
    } else {
        return None;
    };

    if tail.len() != HLC_ENCODED_LEN + 1 + 16 || tail.as_bytes()[HLC_ENCODED_LEN] != b'-' {
        return None;
    }
    let hlc_str = &tail[..HLC_ENCODED_LEN];
    let hash16 = &tail[HLC_ENCODED_LEN + 1..];
    if !hash16
        .bytes()
        .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    let hlc_max = Hlc::from_str(hlc_str).ok()?;
    Some(ParsedPackfileKey {
        writer_device_id: dev.to_string(),
        filename: filename.to_string(),
        pack_class,
        is_l1,
        hlc_max,
        hash16: hash16.to_string(),
    })
}

pub fn writer_wal_prefix(device_id: &str) -> StorageResult<String> {
    let dev = validate_writer_device_id(device_id)?;
    Ok(format!("{WRITERS_PREFIX}{dev}/wal/"))
}

pub fn writer_cursor_key(device_id: &str) -> StorageResult<String> {
    let dev = validate_writer_device_id(device_id)?;
    Ok(format!("{WRITERS_PREFIX}{dev}/cursor.json"))
}

pub fn wal_segment_filename(hlc_max: Hlc, segment_uuid: Uuid) -> String {
    format!("{}-{}.hwal", hlc_max.encode(), segment_uuid.hyphenated())
}

pub fn wal_segment_key(device_id: &str, filename: &str) -> StorageResult<String> {
    let dev = validate_writer_device_id(device_id)?;
    Ok(format!("{WRITERS_PREFIX}{dev}/wal/{filename}"))
}

pub fn parse_writer_cursor_key(key: &str) -> Option<String> {
    let rest = key.strip_prefix(WRITERS_PREFIX)?;
    let dev = rest.strip_suffix("/cursor.json")?;
    validate_writer_device_id(dev).ok().map(ToString::to_string)
}

pub fn parse_wal_segment_key(key: &str) -> Option<ParsedWalKey> {
    let rest = key.strip_prefix(WRITERS_PREFIX)?;
    let (dev, after_dev) = rest.split_once("/wal/")?;
    if validate_writer_device_id(dev).is_err() || after_dev.contains('/') {
        return None;
    }
    let stem = after_dev.strip_suffix(".hwal")?;
    // `<hlc_max (34 chars)>-<uuid (36 chars)>`
    if stem.len() <= HLC_ENCODED_LEN + 1 || stem.as_bytes()[HLC_ENCODED_LEN] != b'-' {
        return None;
    }
    let hlc_str = &stem[..HLC_ENCODED_LEN];
    let uuid_str = &stem[HLC_ENCODED_LEN + 1..];
    let hlc_max = Hlc::from_str(hlc_str).ok()?;
    let segment_uuid = Uuid::parse_str(uuid_str).ok()?;
    Some(ParsedWalKey {
        writer_device_id: dev.to_string(),
        filename: after_dev.to_string(),
        hlc_max,
        segment_uuid,
    })
}

pub fn epoch_filename(epoch_seq: u64, hlc_max: Hlc, sha8: &str) -> String {
    format!("{epoch_seq:016x}-{}-{sha8}.hepoch", hlc_max.encode())
}

pub fn epoch_key(filename: &str) -> String {
    format!("{EPOCHS_PREFIX}{filename}")
}

pub fn parse_epoch_key(key: &str) -> Option<ParsedEpochKey> {
    let filename = key.strip_prefix(EPOCHS_PREFIX)?;
    if filename.contains('/') {
        return None;
    }
    let stem = filename.strip_suffix(".hepoch")?;
    // `<epoch_seq:016x>-<hlc_max (34 chars)>-<sha8 (8 chars)>`
    let min_len = 16 + 1 + HLC_ENCODED_LEN + 1 + 8;
    if stem.len() != min_len {
        return None;
    }
    let bytes = stem.as_bytes();
    if bytes[16] != b'-' || bytes[16 + 1 + HLC_ENCODED_LEN] != b'-' {
        return None;
    }
    let seq_str = &stem[..16];
    let hlc_str = &stem[17..17 + HLC_ENCODED_LEN];
    let sha8 = &stem[17 + HLC_ENCODED_LEN + 1..];
    if !seq_str
        .bytes()
        .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        || !sha8
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    let epoch_seq = u64::from_str_radix(seq_str, 16).ok()?;
    let hlc_max = Hlc::from_str(hlc_str).ok()?;
    Some(ParsedEpochKey {
        filename: filename.to_string(),
        epoch_seq,
        hlc_max,
        sha8: sha8.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use huma_core::hash::sha256_bytes;

    #[test]
    fn round_trips_all_v2_layout_keys() {
        let hash = ContentHash::from_bytes(sha256_bytes(b"sample"));
        let pk = pack_key(&hash);
        assert!(pk.starts_with("v2/objects/packs/"));
        assert!(pk.ends_with(".hpack"));
        assert_eq!(parse_pack_key(&pk), Some(hash.clone()));

        let ck = chunk_key(&hash);
        assert!(ck.starts_with("v2/objects/chunks/"));
        assert!(ck.ends_with(".hchk"));
        assert_eq!(parse_chunk_key(&ck), Some(hash));

        let node = Hlc::node_id_from_device("mac-studio-4a1b");
        let hlc = Hlc::new(1_733_200_000_000, 7, node).unwrap();
        let seg_id = Uuid::now_v7();
        let wf = wal_segment_filename(hlc, seg_id);
        let wk = wal_segment_key("mac-studio-4a1b", &wf).unwrap();
        let parsed_wal = parse_wal_segment_key(&wk).unwrap();
        assert_eq!(parsed_wal.writer_device_id, "mac-studio-4a1b");
        assert_eq!(parsed_wal.filename, wf);
        assert_eq!(parsed_wal.hlc_max, hlc);
        assert_eq!(parsed_wal.segment_uuid, seg_id);

        let cur = writer_cursor_key("mac-studio-4a1b").unwrap();
        assert_eq!(
            parse_writer_cursor_key(&cur).as_deref(),
            Some("mac-studio-4a1b")
        );

        let ef = epoch_filename(42, hlc, "deadbeef");
        let ek = epoch_key(&ef);
        let parsed_ep = parse_epoch_key(&ek).unwrap();
        assert_eq!(parsed_ep.epoch_seq, 42);
        assert_eq!(parsed_ep.hlc_max, hlc);
        assert_eq!(parsed_ep.sha8, "deadbeef");

        let hash_hex = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let pf_text = packfile_key("mac-studio-4a1b", PackClass::Text, hlc, hash_hex).unwrap();
        assert!(pf_text.starts_with("v2/packfiles/mac-studio-4a1b/text-"));
        assert!(pf_text.ends_with(".hpak"));
        let parsed_pf = parse_packfile_key(&pf_text).unwrap();
        assert_eq!(parsed_pf.writer_device_id, "mac-studio-4a1b");
        assert_eq!(parsed_pf.pack_class, PackClass::Text);
        assert!(!parsed_pf.is_l1);
        assert_eq!(parsed_pf.hlc_max, hlc);
        assert_eq!(parsed_pf.hash16, "0123456789abcdef");

        let pf_l1 = l1_packfile_key(PackClass::Text, hlc, hash_hex).unwrap();
        assert!(pf_l1.starts_with("v2/packfiles/l1/text-l1-"));
        let parsed_l1 = parse_packfile_key(&pf_l1).unwrap();
        assert_eq!(parsed_l1.pack_class, PackClass::Text);
        assert!(parsed_l1.is_l1);
        assert_eq!(parsed_l1.hlc_max, hlc);
        assert_eq!(parsed_l1.hash16, "0123456789abcdef");
    }
}
