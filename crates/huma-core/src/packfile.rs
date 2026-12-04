//! Append-only immutable packfile container format `HPAK1` (Huma v2.1.0 Plan C).
//!
//! Two packfile classes share one 16-byte header + Zstd-compressed JSON footer index + 16-byte trailer:
//! - [`PackClass::Text`] (4–8 MiB solid Zstd bundle of small `.hpack` & disaggregated `TurnBlob`
//!   entries): compresses all entries together in a single solid Zstd frame to share dictionary
//!   context across repetitive JSONL packs and allow one HTTP GET to hydrate an entire batch.
//! - [`PackClass::Mirror`] (16–32 MiB Range-addressable bundle of FastCDC `.hchk` entries): lays
//!   out each pre-encoded/individually-encrypted entry sequentially at exact `(offset, length)`
//!   byte spans so `Range: bytes=offset-(offset+length-1)` fetches any single chunk with zero
//!   read amplification.
//!
//! ## Binary Layout
//! ```text
//! Offset  Size  Field
//! 0       6     magic = b"HPAK1\x01"
//! 6       2     flags: u16 LE (bit 0: 0 = Text/solid-zstd, 1 = Mirror/per-entry-range)
//! 8       4     entry_count: u32 LE
//! 12      4     reserved: u32 LE (must be 0)
//! 16      N     body:
//!                 - Text:   single Zstd frame decompressing to concatenated entry slices
//!                 - Mirror: raw sequential entry slices at exact file offsets >= 16
//! 16+N    M     footer index: Zstd-compressed UTF-8 JSON `PackfileIndex`
//! 16+N+M  16    trailer: index_offset: u64 LE, index_len: u32 LE, magic: b"KAPH"
//! ```

use crate::error::{CoreError, CoreResult};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::io::Cursor;
use std::str::FromStr;

/// 6-byte container header magic (`"HPAK1"` + format version byte `0x01`).
pub const HPAK1_MAGIC: &[u8; 6] = b"HPAK1\x01";

/// 4-byte reversed magic at the end of the 16-byte footer trailer.
pub const HPAK1_TRAILER_MAGIC: &[u8; 4] = b"KAPH";

/// Fixed `HPAK1` header length in bytes.
pub const HPAK1_HEADER_LEN: usize = 16;

/// Fixed `HPAK1` trailer length in bytes.
pub const HPAK1_TRAILER_LEN: usize = 16;

/// Flag bit 0 (`0 = PackClass::Text`, `1 = PackClass::Mirror`).
pub const HPAK1_FLAG_MIRROR: u16 = 0x0001;

/// Default Zstd compression level for `Text` packfiles and footer indexes.
pub const HPAK1_DEFAULT_ZSTD_LEVEL: i32 = 3;

/// Packfile storage class determining wire layout and remote fetch strategy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PackClass {
    /// Solid Zstd-compressed bundle of small `.hpack` / `TurnBlob` objects (single GET).
    Text,
    /// Per-entry Range-addressable bundle of FastCDC `.hchk` mirror chunks (HTTP Range GET).
    Mirror,
}

impl PackClass {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Mirror => "mirror",
        }
    }
}

impl fmt::Display for PackClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for PackClass {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "text" => Ok(Self::Text),
            "mirror" => Ok(Self::Mirror),
            other => Err(CoreError::InvalidIdentifier {
                kind: "PackClass",
                value: other.to_string(),
                reason: "expected text or mirror".to_string(),
            }),
        }
    }
}

/// Logical object kind stored inside an `HPAK1` packfile container.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PackObjectKind {
    Pack,
    Chunk,
    TurnBlob,
}

impl PackObjectKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pack => "pack",
            Self::Chunk => "chunk",
            Self::TurnBlob => "turn_blob",
        }
    }
}

impl fmt::Display for PackObjectKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for PackObjectKind {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "pack" => Ok(Self::Pack),
            "chunk" => Ok(Self::Chunk),
            "turn_blob" => Ok(Self::TurnBlob),
            other => Err(CoreError::InvalidIdentifier {
                kind: "PackObjectKind",
                value: other.to_string(),
                reason: "expected pack, chunk, or turn_blob".to_string(),
            }),
        }
    }
}

/// Remote packfile locator recorded in `HWAL1` segments (`HwalSegment.object_locations`) and
/// persisted in SQLite `remote_objects`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackObjectLoc {
    pub object_kind: String,
    pub object_hash: String,
    pub packfile_key: String,
    pub offset: u64,
    pub length: u32,
    pub pack_class: PackClass,
    pub wire_bytes: u64,
}

/// Single object payload supplied to [`encode_text_packfile`] or [`encode_mirror_packfile`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackfileEntryInput {
    pub kind: PackObjectKind,
    pub hash: String,
    /// Wire/entry bytes to store in the container.
    pub bytes: Vec<u8>,
    /// Uncompressed raw byte length of the underlying object (for quota/index reporting).
    pub raw_bytes: u64,
}

/// Decoded object entry returned by [`decode_text_packfile`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackfileEntryOutput {
    pub kind: PackObjectKind,
    pub hash: String,
    pub bytes: Vec<u8>,
    pub raw_bytes: u64,
}

/// Byte-range descriptor stored in [`PackfileIndex`] and returned in [`EncodedPackfile::spans`].
///
/// - For [`PackClass::Mirror`]: `offset` is the **exact byte offset in the `.hpak` file** (`>= 16`),
///   so `HTTP Range: bytes={offset}-{offset + length - 1}` extracts the entry directly.
/// - For [`PackClass::Text`]: `offset` is the byte offset inside the decompressed solid body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackfileEntrySpan {
    pub kind: PackObjectKind,
    pub hash: String,
    pub offset: u64,
    pub length: u32,
    pub raw_bytes: u64,
}

/// Footer table-of-contents compressed with Zstd at `[index_offset .. index_offset + index_len]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackfileIndex {
    pub pack_class: PackClass,
    pub entry_count: u32,
    pub entries: Vec<PackfileEntrySpan>,
}

/// Complete encoded `HPAK1` container together with its entry spans and index locator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedPackfile {
    pub pack_class: PackClass,
    pub bytes: Vec<u8>,
    pub spans: Vec<PackfileEntrySpan>,
    pub index_offset: u64,
    pub index_len: u32,
    pub raw_bytes_total: u64,
}

// ---------------------------------------------------------------------------
// Encode APIs
// ---------------------------------------------------------------------------

/// Encodes `entries` into a solid Zstd-compressed [`PackClass::Text`] `HPAK1` container.
///
/// All entry payloads are concatenated into one contiguous buffer and compressed in a single
/// Zstd frame so dictionary state is shared across small JSONL `.hpack` and `TurnBlob` objects.
pub fn encode_text_packfile(
    entries: &[PackfileEntryInput],
    zstd_level: i32,
) -> CoreResult<EncodedPackfile> {
    let entry_count = u32::try_from(entries.len()).map_err(|_| {
        CoreError::Serialization(format!(
            "HPAK1 entry count {} exceeds u32::MAX",
            entries.len()
        ))
    })?;

    let mut total_payload_len = 0usize;
    for entry in entries {
        validate_entry_input(entry)?;
        total_payload_len = total_payload_len.checked_add(entry.bytes.len()).ok_or_else(|| {
            CoreError::Serialization("HPAK1 text bundle size overflow".to_string())
        })?;
    }

    let mut raw_bundle = Vec::with_capacity(total_payload_len);
    let mut spans = Vec::with_capacity(entries.len());
    let mut raw_bytes_total = 0u64;

    for entry in entries {
        let offset = raw_bundle.len() as u64;
        let length = u32::try_from(entry.bytes.len()).map_err(|_| {
            CoreError::Serialization(format!(
                "HPAK1 entry '{}' length {} exceeds u32::MAX",
                entry.hash,
                entry.bytes.len()
            ))
        })?;
        raw_bundle.extend_from_slice(&entry.bytes);
        raw_bytes_total = raw_bytes_total.saturating_add(entry.raw_bytes);
        spans.push(PackfileEntrySpan {
            kind: entry.kind,
            hash: entry.hash.clone(),
            offset,
            length,
            raw_bytes: entry.raw_bytes,
        });
    }

    let compressed_body = zstd::bulk::compress(&raw_bundle, zstd_level)?;
    let index = PackfileIndex {
        pack_class: PackClass::Text,
        entry_count,
        entries: spans.clone(),
    };
    let index_json = serde_json::to_vec(&index)?;
    let compressed_index = zstd::bulk::compress(&index_json, zstd_level)?;

    let index_offset = (HPAK1_HEADER_LEN as u64)
        .checked_add(compressed_body.len() as u64)
        .ok_or_else(|| CoreError::Serialization("HPAK1 index_offset overflow".to_string()))?;
    let index_len = u32::try_from(compressed_index.len()).map_err(|_| {
        CoreError::Serialization(format!(
            "HPAK1 compressed index length {} exceeds u32::MAX",
            compressed_index.len()
        ))
    })?;

    let mut bytes = Vec::with_capacity(
        HPAK1_HEADER_LEN + compressed_body.len() + compressed_index.len() + HPAK1_TRAILER_LEN,
    );
    write_header(&mut bytes, 0u16, entry_count);
    bytes.extend_from_slice(&compressed_body);
    bytes.extend_from_slice(&compressed_index);
    write_trailer(&mut bytes, index_offset, index_len);

    Ok(EncodedPackfile {
        pack_class: PackClass::Text,
        bytes,
        spans,
        index_offset,
        index_len,
        raw_bytes_total,
    })
}

/// Encodes `entries` into a Range-addressable [`PackClass::Mirror`] `HPAK1` container.
///
/// Each entry's exact `bytes` are stored sequentially starting at file offset `16` without an
/// outer compression wrapper, so remote readers can fetch any entry via a single HTTP Range GET
/// `bytes={span.offset}-{span.offset + span.length - 1}`.
pub fn encode_mirror_packfile(entries: &[PackfileEntryInput]) -> CoreResult<EncodedPackfile> {
    let entry_count = u32::try_from(entries.len()).map_err(|_| {
        CoreError::Serialization(format!(
            "HPAK1 entry count {} exceeds u32::MAX",
            entries.len()
        ))
    })?;

    let mut total_body_len = 0usize;
    for entry in entries {
        validate_entry_input(entry)?;
        total_body_len = total_body_len.checked_add(entry.bytes.len()).ok_or_else(|| {
            CoreError::Serialization("HPAK1 mirror bundle size overflow".to_string())
        })?;
    }

    let mut spans = Vec::with_capacity(entries.len());
    let mut raw_bytes_total = 0u64;
    let mut file_cursor = HPAK1_HEADER_LEN as u64;

    for entry in entries {
        let length = u32::try_from(entry.bytes.len()).map_err(|_| {
            CoreError::Serialization(format!(
                "HPAK1 mirror entry '{}' length {} exceeds u32::MAX",
                entry.hash,
                entry.bytes.len()
            ))
        })?;
        spans.push(PackfileEntrySpan {
            kind: entry.kind,
            hash: entry.hash.clone(),
            offset: file_cursor,
            length,
            raw_bytes: entry.raw_bytes,
        });
        file_cursor = file_cursor
            .checked_add(u64::from(length))
            .ok_or_else(|| CoreError::Serialization("HPAK1 mirror offset overflow".to_string()))?;
        raw_bytes_total = raw_bytes_total.saturating_add(entry.raw_bytes);
    }

    let index = PackfileIndex {
        pack_class: PackClass::Mirror,
        entry_count,
        entries: spans.clone(),
    };
    let index_json = serde_json::to_vec(&index)?;
    let compressed_index = zstd::bulk::compress(&index_json, HPAK1_DEFAULT_ZSTD_LEVEL)?;

    let index_offset = file_cursor;
    let index_len = u32::try_from(compressed_index.len()).map_err(|_| {
        CoreError::Serialization(format!(
            "HPAK1 compressed index length {} exceeds u32::MAX",
            compressed_index.len()
        ))
    })?;

    let mut bytes = Vec::with_capacity(
        HPAK1_HEADER_LEN + total_body_len + compressed_index.len() + HPAK1_TRAILER_LEN,
    );
    write_header(&mut bytes, HPAK1_FLAG_MIRROR, entry_count);
    for entry in entries {
        bytes.extend_from_slice(&entry.bytes);
    }
    bytes.extend_from_slice(&compressed_index);
    write_trailer(&mut bytes, index_offset, index_len);

    Ok(EncodedPackfile {
        pack_class: PackClass::Mirror,
        bytes,
        spans,
        index_offset,
        index_len,
        raw_bytes_total,
    })
}

// ---------------------------------------------------------------------------
// Decode & Slice Extraction APIs
// ---------------------------------------------------------------------------

/// Parses the 16-byte `HPAK1` trailer (`index_offset: u64 LE`, `index_len: u32 LE`, `b"KAPH"`).
pub fn read_packfile_trailer(tail_16: &[u8]) -> CoreResult<(u64, u32)> {
    if tail_16.len() != HPAK1_TRAILER_LEN {
        return Err(CoreError::Serialization(format!(
            "HPAK1 trailer must be exactly {HPAK1_TRAILER_LEN} bytes, got {}",
            tail_16.len()
        )));
    }
    if &tail_16[12..16] != HPAK1_TRAILER_MAGIC {
        return Err(CoreError::Serialization(
            "invalid HPAK1 trailer magic (expected 'KAPH')".to_string(),
        ));
    }
    let index_offset = u64::from_le_bytes([
        tail_16[0], tail_16[1], tail_16[2], tail_16[3], tail_16[4], tail_16[5], tail_16[6],
        tail_16[7],
    ]);
    let index_len = u32::from_le_bytes([tail_16[8], tail_16[9], tail_16[10], tail_16[11]]);
    Ok((index_offset, index_len))
}

/// Decodes a Zstd-compressed [`PackfileIndex`] payload (either the raw compressed index slice
/// fetched via Range GET `[index_offset .. index_offset + index_len]`, or a complete `HPAK1`
/// container buffer).
pub fn decode_packfile_index(bytes: &[u8]) -> CoreResult<PackfileIndex> {
    let index_slice = if bytes.len() >= HPAK1_HEADER_LEN + HPAK1_TRAILER_LEN
        && &bytes[0..6] == HPAK1_MAGIC
    {
        let (pack_class, entry_count, index_offset, index_len) = parse_and_validate_frame(bytes)?;
        let start = usize::try_from(index_offset).map_err(|_| {
            CoreError::Serialization("HPAK1 index_offset exceeds platform usize".to_string())
        })?;
        let end = start.checked_add(index_len as usize).ok_or_else(|| {
            CoreError::Serialization("HPAK1 index slice overflow".to_string())
        })?;
        let index: PackfileIndex = decode_compressed_index_slice(&bytes[start..end])?;
        if index.pack_class != pack_class || index.entry_count != entry_count {
            return Err(CoreError::Serialization(format!(
                "HPAK1 header/index mismatch: header=({pack_class}, {entry_count}), index=({}, {})",
                index.pack_class, index.entry_count
            )));
        }
        return Ok(index);
    } else {
        bytes
    };

    decode_compressed_index_slice(index_slice)
}

/// Decodes a complete [`PackClass::Text`] `HPAK1` container into all contained entries.
pub fn decode_text_packfile(bytes: &[u8]) -> CoreResult<Vec<PackfileEntryOutput>> {
    let (pack_class, entry_count, index_offset, index_len) = parse_and_validate_frame(bytes)?;
    if pack_class != PackClass::Text {
        return Err(CoreError::Serialization(format!(
            "expected HPAK1 Text packfile, found {pack_class}"
        )));
    }

    let idx_start = usize::try_from(index_offset).map_err(|_| {
        CoreError::Serialization("HPAK1 index_offset exceeds platform usize".to_string())
    })?;
    let idx_end = idx_start.checked_add(index_len as usize).ok_or_else(|| {
        CoreError::Serialization("HPAK1 index slice overflow".to_string())
    })?;

    let index = decode_compressed_index_slice(&bytes[idx_start..idx_end])?;
    if index.pack_class != PackClass::Text {
        return Err(CoreError::Serialization(format!(
            "HPAK1 index class mismatch: expected text, got {}",
            index.pack_class
        )));
    }
    if index.entry_count != entry_count || index.entries.len() != entry_count as usize {
        return Err(CoreError::Serialization(format!(
            "HPAK1 entry count mismatch: header={entry_count}, index.entry_count={}, entries={}",
            index.entry_count,
            index.entries.len()
        )));
    }

    let compressed_body = &bytes[HPAK1_HEADER_LEN..idx_start];
    let raw_bundle = zstd::stream::decode_all(Cursor::new(compressed_body))?;

    let mut out = Vec::with_capacity(index.entries.len());
    for span in index.entries {
        let start = usize::try_from(span.offset).map_err(|_| {
            CoreError::Serialization(format!(
                "HPAK1 text span offset {} exceeds platform usize",
                span.offset
            ))
        })?;
        let end = start.checked_add(span.length as usize).ok_or_else(|| {
            CoreError::Serialization("HPAK1 text span length overflow".to_string())
        })?;
        if end > raw_bundle.len() {
            return Err(CoreError::Serialization(format!(
                "HPAK1 text span [{}..{}] out of bounds for decompressed body ({} bytes)",
                start,
                end,
                raw_bundle.len()
            )));
        }
        out.push(PackfileEntryOutput {
            kind: span.kind,
            hash: span.hash,
            bytes: raw_bundle[start..end].to_vec(),
            raw_bytes: span.raw_bytes,
        });
    }

    Ok(out)
}

/// Extracts a single entry slice `[offset .. offset + length]` from a [`PackClass::Mirror`]
/// `HPAK1` container after validating container framing and strict body bounds.
pub fn extract_mirror_entry_slice(
    packfile_bytes: &[u8],
    offset: u64,
    length: u32,
) -> CoreResult<Vec<u8>> {
    let (pack_class, _entry_count, index_offset, _index_len) =
        parse_and_validate_frame(packfile_bytes)?;
    if pack_class != PackClass::Mirror {
        return Err(CoreError::Serialization(format!(
            "extract_mirror_entry_slice requires Mirror packfile, found {pack_class}"
        )));
    }

    if offset < HPAK1_HEADER_LEN as u64 {
        return Err(CoreError::Serialization(format!(
            "HPAK1 mirror slice offset {offset} falls inside 16-byte header"
        )));
    }
    let end_u64 = offset.checked_add(u64::from(length)).ok_or_else(|| {
        CoreError::Serialization("HPAK1 mirror slice end overflow".to_string())
    })?;
    if end_u64 > index_offset {
        return Err(CoreError::Serialization(format!(
            "HPAK1 mirror slice [{offset}..{end_u64}] exceeds body boundary {index_offset}"
        )));
    }

    let start = usize::try_from(offset).map_err(|_| {
        CoreError::Serialization("HPAK1 mirror slice offset exceeds platform usize".to_string())
    })?;
    let end = usize::try_from(end_u64).map_err(|_| {
        CoreError::Serialization("HPAK1 mirror slice end exceeds platform usize".to_string())
    })?;
    Ok(packfile_bytes[start..end].to_vec())
}

// ---------------------------------------------------------------------------
// Internal Framing Helpers
// ---------------------------------------------------------------------------

fn validate_entry_input(entry: &PackfileEntryInput) -> CoreResult<()> {
    if entry.hash.trim().is_empty() {
        return Err(CoreError::Serialization(
            "HPAK1 entry hash must not be empty".to_string(),
        ));
    }
    Ok(())
}

fn write_header(out: &mut Vec<u8>, flags: u16, entry_count: u32) {
    out.extend_from_slice(HPAK1_MAGIC);
    out.extend_from_slice(&flags.to_le_bytes());
    out.extend_from_slice(&entry_count.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
}

fn write_trailer(out: &mut Vec<u8>, index_offset: u64, index_len: u32) {
    out.extend_from_slice(&index_offset.to_le_bytes());
    out.extend_from_slice(&index_len.to_le_bytes());
    out.extend_from_slice(HPAK1_TRAILER_MAGIC);
}

fn parse_and_validate_frame(bytes: &[u8]) -> CoreResult<(PackClass, u32, u64, u32)> {
    if bytes.len() < HPAK1_HEADER_LEN + HPAK1_TRAILER_LEN {
        return Err(CoreError::Serialization(format!(
            "HPAK1 buffer too short: {} bytes (minimum {})",
            bytes.len(),
            HPAK1_HEADER_LEN + HPAK1_TRAILER_LEN
        )));
    }
    if &bytes[0..6] != HPAK1_MAGIC {
        return Err(CoreError::Serialization(
            "invalid HPAK1 header magic".to_string(),
        ));
    }
    let flags = u16::from_le_bytes([bytes[6], bytes[7]]);
    if flags & !HPAK1_FLAG_MIRROR != 0 {
        return Err(CoreError::Serialization(format!(
            "unsupported HPAK1 flags: 0x{flags:04x}"
        )));
    }
    let pack_class = if flags & HPAK1_FLAG_MIRROR != 0 {
        PackClass::Mirror
    } else {
        PackClass::Text
    };
    let entry_count = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    let reserved = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
    if reserved != 0 {
        return Err(CoreError::Serialization(format!(
            "non-zero HPAK1 reserved header field: 0x{reserved:08x}"
        )));
    }

    let trailer_start = bytes.len() - HPAK1_TRAILER_LEN;
    let (index_offset, index_len) = read_packfile_trailer(&bytes[trailer_start..])?;

    if index_offset < HPAK1_HEADER_LEN as u64 {
        return Err(CoreError::Serialization(format!(
            "HPAK1 index_offset {index_offset} overlaps 16-byte header"
        )));
    }
    let index_end = index_offset
        .checked_add(u64::from(index_len))
        .ok_or_else(|| CoreError::Serialization("HPAK1 index end overflow".to_string()))?;
    if index_end != trailer_start as u64 {
        return Err(CoreError::Serialization(format!(
            "HPAK1 index end {index_end} does not match trailer start {trailer_start}"
        )));
    }

    Ok((pack_class, entry_count, index_offset, index_len))
}

fn decode_compressed_index_slice(slice: &[u8]) -> CoreResult<PackfileIndex> {
    let json_bytes = zstd::stream::decode_all(Cursor::new(slice))?;
    let index: PackfileIndex = serde_json::from_slice(&json_bytes)?;
    if index.entries.len() != index.entry_count as usize {
        return Err(CoreError::Serialization(format!(
            "HPAK1 index entry_count {} does not match entries len {}",
            index.entry_count,
            index.entries.len()
        )));
    }
    Ok(index)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_packfile_round_trips_and_beats_uncompressed_size_on_repetitive_packs() {
        let mut inputs = Vec::new();
        for i in 0..40 {
            let payload = format!(
                r#"{{"sessionId":"01950000-0000-7000-8000-000000000001","harness":"claude_code","role":"assistant","turnIndex":{i},"content":"Repeated architecture summary about HPAK1 solid Zstd bundles sharing dictionary across small JSONL packs."}}"#
            )
            .into_bytes();
            let raw_len = payload.len() as u64;
            inputs.push(PackfileEntryInput {
                kind: if i % 4 == 0 {
                    PackObjectKind::TurnBlob
                } else {
                    PackObjectKind::Pack
                },
                hash: format!("{i:064x}"),
                bytes: payload,
                raw_bytes: raw_len,
            });
        }

        let encoded = encode_text_packfile(&inputs, HPAK1_DEFAULT_ZSTD_LEVEL).unwrap();
        assert_eq!(encoded.pack_class, PackClass::Text);
        assert_eq!(&encoded.bytes[0..6], HPAK1_MAGIC);
        assert_eq!(u16::from_le_bytes([encoded.bytes[6], encoded.bytes[7]]), 0);
        assert_eq!(
            u32::from_le_bytes([
                encoded.bytes[8],
                encoded.bytes[9],
                encoded.bytes[10],
                encoded.bytes[11],
            ]),
            40
        );
        assert_eq!(encoded.spans.len(), 40);

        // Solid Zstd must compress 40 repetitive JSON packs dramatically smaller than raw sum.
        assert!(
            (encoded.bytes.len() as u64) * 3 < encoded.raw_bytes_total,
            "expected >3x compression: wire={} raw={}",
            encoded.bytes.len(),
            encoded.raw_bytes_total
        );

        // Trailer + range-slice index decode
        let tail = &encoded.bytes[encoded.bytes.len() - 16..];
        let (idx_off, idx_len) = read_packfile_trailer(tail).unwrap();
        assert_eq!(idx_off, encoded.index_offset);
        assert_eq!(idx_len, encoded.index_len);

        let idx_slice = &encoded.bytes[idx_off as usize..(idx_off as usize + idx_len as usize)];
        let idx = decode_packfile_index(idx_slice).unwrap();
        assert_eq!(idx.pack_class, PackClass::Text);
        assert_eq!(idx.entry_count, 40);
        assert_eq!(idx.entries, encoded.spans);

        // Also supports decoding index directly from full container buffer
        assert_eq!(decode_packfile_index(&encoded.bytes).unwrap(), idx);

        // Full solid decode restores every entry byte-for-byte
        let decoded = decode_text_packfile(&encoded.bytes).unwrap();
        assert_eq!(decoded.len(), inputs.len());
        for (inp, out) in inputs.iter().zip(decoded.iter()) {
            assert_eq!(out.kind, inp.kind);
            assert_eq!(out.hash, inp.hash);
            assert_eq!(out.bytes, inp.bytes);
            assert_eq!(out.raw_bytes, inp.raw_bytes);
        }

        // Calling mirror extractor on a Text packfile must fail cleanly
        assert!(extract_mirror_entry_slice(&encoded.bytes, 16, 4).is_err());
    }

    #[test]
    fn mirror_packfile_supports_exact_zero_amplification_byte_range_slicing() {
        let entries = vec![
            PackfileEntryInput {
                kind: PackObjectKind::Chunk,
                hash: format!("{:064x}", 1),
                bytes: vec![0xAA; 1024],
                raw_bytes: 4096,
            },
            PackfileEntryInput {
                kind: PackObjectKind::Chunk,
                hash: format!("{:064x}", 2),
                bytes: (0..2500).map(|i| (i % 251) as u8).collect(),
                raw_bytes: 8192,
            },
            PackfileEntryInput {
                kind: PackObjectKind::Chunk,
                hash: format!("{:064x}", 3),
                bytes: vec![0x55; 777],
                raw_bytes: 777,
            },
        ];

        let encoded = encode_mirror_packfile(&entries).unwrap();
        assert_eq!(encoded.pack_class, PackClass::Mirror);
        assert_eq!(
            u16::from_le_bytes([encoded.bytes[6], encoded.bytes[7]]),
            HPAK1_FLAG_MIRROR
        );
        assert_eq!(encoded.spans.len(), 3);
        assert_eq!(encoded.spans[0].offset, 16);
        assert_eq!(encoded.spans[0].length, 1024);
        assert_eq!(encoded.spans[1].offset, 16 + 1024);
        assert_eq!(encoded.spans[1].length, 2500);
        assert_eq!(encoded.spans[2].offset, 16 + 1024 + 2500);
        assert_eq!(encoded.spans[2].length, 777);

        // Simulate HTTP Range GETs directly against the container bytes
        for (entry, span) in entries.iter().zip(encoded.spans.iter()) {
            let direct_range = &encoded.bytes
                [span.offset as usize..(span.offset as usize + span.length as usize)];
            assert_eq!(direct_range, entry.bytes.as_slice());

            let extracted =
                extract_mirror_entry_slice(&encoded.bytes, span.offset, span.length).unwrap();
            assert_eq!(extracted, entry.bytes);
        }

        // Trailer + footer index match spans exactly
        let (idx_off, idx_len) =
            read_packfile_trailer(&encoded.bytes[encoded.bytes.len() - 16..]).unwrap();
        assert_eq!(idx_off, 16 + 1024 + 2500 + 777);
        let idx = decode_packfile_index(
            &encoded.bytes[idx_off as usize..(idx_off as usize + idx_len as usize)],
        )
        .unwrap();
        assert_eq!(idx.pack_class, PackClass::Mirror);
        assert_eq!(idx.entries, encoded.spans);

        // Reject out-of-bounds or header-overlapping range extraction
        assert!(extract_mirror_entry_slice(&encoded.bytes, 0, 16).is_err());
        assert!(extract_mirror_entry_slice(&encoded.bytes, idx_off, 1).is_err());
        assert!(decode_text_packfile(&encoded.bytes).is_err());
    }

    #[test]
    fn rejects_corrupt_magic_trailer_and_truncation() {
        assert!(read_packfile_trailer(&[0u8; 15]).is_err());
        assert!(read_packfile_trailer(&[0u8; 16]).is_err());

        let encoded = encode_text_packfile(
            &[PackfileEntryInput {
                kind: PackObjectKind::Pack,
                hash: format!("{:064x}", 99),
                bytes: b"hello".to_vec(),
                raw_bytes: 5,
            }],
            3,
        )
        .unwrap();

        let mut bad_magic = encoded.bytes.clone();
        bad_magic[0] = b'X';
        assert!(decode_text_packfile(&bad_magic).is_err());

        let mut bad_trailer = encoded.bytes.clone();
        let last = bad_trailer.len() - 1;
        bad_trailer[last] = b'Z';
        assert!(decode_text_packfile(&bad_trailer).is_err());

        assert!(decode_text_packfile(&encoded.bytes[..encoded.bytes.len() - 1]).is_err());
    }
}
