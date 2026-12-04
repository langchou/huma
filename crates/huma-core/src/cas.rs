//! FastCDC v2020 + Zstd + `HPACK1` content-addressed storage (`PHASE1_SPEC.md` §4.1, §4.2, §5.1).
//!
//! Stores immutable chunks at `<root>/objects/chunks/<hash[0..2]>/<hash>.hchk` and immutable
//! batch packs at `<root>/objects/packs/<pack_hash[0..2]>/<pack_hash>.hpack`.

use crate::error::{CoreError, CoreResult};
use crate::hash::{hash_chunk, hash_pack, sha256_bytes, to_canonical_json_bytes};
use crate::ids::ContentHash;
use crate::model::{SnapshotObject, TurnObject};
use serde::Serialize;
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub use crate::traits::{
    CasStore, ChunkedBlobReceipt, PackEntry, PackEntryKind, PackReceipt, FASTCDC_AVG_SIZE,
    FASTCDC_MAX_SIZE, FASTCDC_MIN_SIZE, HPACK_CODEC_RAW, HPACK_CODEC_ZSTD, HPACK_MAGIC,
    HPACK_VERSION,
};

/// Default Zstd compression level for chunks and packs (`PHASE1_SPEC.md` §1.3).
pub const DEFAULT_ZSTD_LEVEL: i32 = 3;

/// Chunk wire format magic (`HCHK1`, `PHASE1_SPEC.md` §4.1).
pub const HCHK_MAGIC: &[u8; 5] = b"HCHK1";
pub const HCHK_VERSION: u8 = 0x01;
pub const HCHK_CODEC_RAW: u8 = 0x00;
pub const HCHK_CODEC_ZSTD: u8 = 0x01;

/// Standard Zstd frame magic bytes (little-endian `0xFD2FB528`), accepted as a read fallback.
const ZSTD_FRAME_MAGIC: [u8; 4] = [0x28, 0xB5, 0x2F, 0xFD];

/// Fixed `HCHK1` header size: 5B magic + 1B version + 1B codec + 4B raw_len BE = 11 bytes.
const HCHK_HEADER_LEN: usize = 11;

/// Fixed `HPACK1` header size: 6B magic + 1B version + 1B codec + 4B entry_count BE = 12 bytes.
const HPACK_HEADER_LEN: usize = 12;

/// Fixed `HPACK1` per-record header size: 1B kind + 4B len BE + 32B raw SHA-256 = 37 bytes.
const HPACK_RECORD_HEADER_LEN: usize = 37;

/// Monotonic process-local counter for atomic temp file names.
static TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Receipt returned by [`LocalCasStore::put_chunk_raw`] and [`LocalCasStore::put_chunk_wire`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkWriteReceipt {
    pub chunk_hash: ContentHash,
    pub raw_bytes: u64,
    pub wire_bytes: u64,
    /// `true` when this call persisted a brand-new chunk; `false` when deduplicated against an existing file.
    pub newly_written: bool,
}

/// Detailed receipt returned by [`LocalCasStore::put_blob_chunked_detailed`] for `local_chunks`
/// tracking and incremental deduplication measurement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetailedChunkedBlobReceipt {
    pub receipt: ChunkedBlobReceipt,
    pub chunks: Vec<ChunkWriteReceipt>,
    pub new_raw_bytes: u64,
    pub new_wire_bytes: u64,
}

// ---------------------------------------------------------------------------
// PackEntry Canonical Constructors
// ---------------------------------------------------------------------------

/// Builds a [`PackEntry`] from any serializable value using RFC 8785 canonical JSON and
/// computing `record_hash = SHA-256(canonical_payload)`.
pub fn pack_entry_from_serializable<T: Serialize>(
    kind: PackEntryKind,
    value: &T,
) -> CoreResult<PackEntry> {
    let payload = to_canonical_json_bytes(value)?;
    let record_hash = ContentHash::from_bytes(sha256_bytes(&payload));
    Ok(PackEntry {
        kind,
        record_hash,
        payload,
    })
}

/// Builds a [`PackEntry`] (`PackEntryKind::TurnObject`) for a [`TurnObject`].
pub fn pack_entry_for_turn(turn: &TurnObject) -> CoreResult<PackEntry> {
    pack_entry_from_serializable(PackEntryKind::TurnObject, turn)
}

/// Builds a [`PackEntry`] (`PackEntryKind::SnapshotObject`) for a [`SnapshotObject`].
pub fn pack_entry_for_snapshot(snapshot: &SnapshotObject) -> CoreResult<PackEntry> {
    pack_entry_from_serializable(PackEntryKind::SnapshotObject, snapshot)
}

/// Builds a [`PackEntry`] (`PackEntryKind::SynthesizeNote`) for a synthesis note payload.
pub fn pack_entry_for_synthesize_note<T: Serialize>(note: &T) -> CoreResult<PackEntry> {
    pack_entry_from_serializable(PackEntryKind::SynthesizeNote, note)
}

// ---------------------------------------------------------------------------
// Pure FastCDC Slicing & HCHK1 / HPACK1 Framing Helpers
// ---------------------------------------------------------------------------

/// Splits `raw` into deterministic FastCDC v2020 byte ranges `(offset, length)` using the fixed
/// protocol constants (`MIN = 64 KiB`, `AVG = 256 KiB`, `MAX = 1 MiB`).
///
/// Per `PHASE1_SPEC.md` §4.1, any blob smaller than or equal to 64 KiB produces a single chunk
/// with zero CDC overhead.
pub fn fastcdc_chunk_ranges(raw: &[u8]) -> Vec<(usize, usize)> {
    if raw.len() <= FASTCDC_MIN_SIZE as usize {
        return vec![(0, raw.len())];
    }

    let chunker = fastcdc::v2020::FastCDC::new(
        raw,
        FASTCDC_MIN_SIZE,
        FASTCDC_AVG_SIZE,
        FASTCDC_MAX_SIZE,
    );
    chunker.map(|c| (c.offset, c.length)).collect()
}

/// Encodes raw chunk bytes into a self-describing `HCHK1` frame using Zstd level 3.
pub fn encode_hchk1(raw: &[u8], zstd_level: i32) -> CoreResult<Vec<u8>> {
    let raw_len = u32::try_from(raw.len()).map_err(|_| {
        CoreError::Serialization(format!("chunk size {} exceeds u32::MAX", raw.len()))
    })?;
    let compressed = zstd::bulk::compress(raw, zstd_level)?;
    let mut out = Vec::with_capacity(HCHK_HEADER_LEN + compressed.len());
    out.extend_from_slice(HCHK_MAGIC);
    out.push(HCHK_VERSION);
    out.push(HCHK_CODEC_ZSTD);
    out.extend_from_slice(&raw_len.to_be_bytes());
    out.extend_from_slice(&compressed);
    Ok(out)
}

/// Decodes an `HCHK1` frame (or raw Zstd chunk fallback) back into raw uncompressed bytes.
pub fn decode_hchk1(wire: &[u8]) -> CoreResult<Vec<u8>> {
    if wire.len() >= HCHK_HEADER_LEN && &wire[0..5] == HCHK_MAGIC {
        let version = wire[5];
        if version != HCHK_VERSION {
            return Err(CoreError::Serialization(format!(
                "unsupported HCHK1 version: 0x{version:02x}"
            )));
        }
        let codec = wire[6];
        let expected_len = u32::from_be_bytes([wire[7], wire[8], wire[9], wire[10]]) as usize;
        let body = &wire[HCHK_HEADER_LEN..];

        let raw = match codec {
            HCHK_CODEC_RAW => body.to_vec(),
            HCHK_CODEC_ZSTD => zstd::stream::decode_all(Cursor::new(body))?,
            other => {
                return Err(CoreError::Serialization(format!(
                    "unsupported HCHK1 codec: 0x{other:02x}"
                )));
            }
        };

        if raw.len() != expected_len {
            return Err(CoreError::Serialization(format!(
                "HCHK1 decoded length mismatch: expected {expected_len}, actual {}",
                raw.len()
            )));
        }
        return Ok(raw);
    }

    // Compatibility fallback for unframed raw Zstd chunks.
    if wire.len() >= 4 && wire[0..4] == ZSTD_FRAME_MAGIC {
        let raw = zstd::stream::decode_all(Cursor::new(wire))?;
        return Ok(raw);
    }

    Err(CoreError::Serialization(
        "unrecognized chunk framing (expected HCHK1 header or Zstd frame)".to_string(),
    ))
}

/// Encodes `entries` into the `HPACK1` binary batch format (`PHASE1_SPEC.md` §4.2).
///
/// Validates every entry's `record_hash == SHA-256(payload)` before writing and returns
/// `(pack_hash, wire_bytes, uncompressed_pack_bytes_len)`.
///
/// `pack_hash` is computed over the canonical uncompressed `HPACK1` representation
/// (`SHA256("huma:pack:v2\0" || uncompressed_pack_bytes)`), making it invariant to codec choice.
pub fn encode_hpack1(entries: &[PackEntry], codec: u8) -> CoreResult<(ContentHash, Vec<u8>, u64)> {
    if codec != HPACK_CODEC_RAW && codec != HPACK_CODEC_ZSTD {
        return Err(CoreError::Serialization(format!(
            "unsupported HPACK1 codec: 0x{codec:02x}"
        )));
    }

    let entry_count = u32::try_from(entries.len()).map_err(|_| {
        CoreError::Serialization(format!("HPACK1 entry count {} exceeds u32::MAX", entries.len()))
    })?;

    let mut raw_stream = Vec::new();
    for entry in entries {
        let actual_hash = ContentHash::from_bytes(sha256_bytes(&entry.payload));
        if entry.record_hash != actual_hash {
            return Err(CoreError::CasCorrupt {
                expected: entry.record_hash.to_string(),
                actual: actual_hash.to_string(),
            });
        }
        let rec_len = u32::try_from(entry.payload.len()).map_err(|_| {
            CoreError::Serialization(format!(
                "HPACK1 record length {} exceeds u32::MAX",
                entry.payload.len()
            ))
        })?;
        raw_stream.push(entry.kind.as_u8());
        raw_stream.extend_from_slice(&rec_len.to_be_bytes());
        raw_stream.extend_from_slice(&entry.record_hash.to_bytes());
        raw_stream.extend_from_slice(&entry.payload);
    }

    // Canonical uncompressed pack bytes used for deterministic PackHash (§2.3).
    let mut canonical_uncompressed = Vec::with_capacity(HPACK_HEADER_LEN + raw_stream.len());
    canonical_uncompressed.extend_from_slice(HPACK_MAGIC);
    canonical_uncompressed.push(HPACK_VERSION);
    canonical_uncompressed.push(HPACK_CODEC_RAW);
    canonical_uncompressed.extend_from_slice(&entry_count.to_be_bytes());
    canonical_uncompressed.extend_from_slice(&raw_stream);

    let pack_hash = hash_pack(&canonical_uncompressed);
    let raw_bytes = canonical_uncompressed.len() as u64;

    let wire = if codec == HPACK_CODEC_RAW {
        canonical_uncompressed
    } else {
        let compressed = zstd::bulk::compress(&raw_stream, DEFAULT_ZSTD_LEVEL)?;
        let mut out = Vec::with_capacity(HPACK_HEADER_LEN + compressed.len());
        out.extend_from_slice(HPACK_MAGIC);
        out.push(HPACK_VERSION);
        out.push(HPACK_CODEC_ZSTD);
        out.extend_from_slice(&entry_count.to_be_bytes());
        out.extend_from_slice(&compressed);
        out
    };

    Ok((pack_hash, wire, raw_bytes))
}

/// Decodes an `HPACK1` binary pack, verifying:
/// 1. Header magic (`"HPACK1"`), version (`0x01`), and codec (`0x00` or `0x01`).
/// 2. Optional `expected_pack_hash` against `hash_pack(canonical_uncompressed)`.
/// 3. Exact `entry_count` framing with no truncation or trailing garbage.
/// 4. Every individual record's `SHA-256(payload) == record_hash` (tamper protection).
pub fn decode_hpack1(
    wire: &[u8],
    expected_pack_hash: Option<&ContentHash>,
) -> CoreResult<(ContentHash, Vec<PackEntry>)> {
    if wire.len() < HPACK_HEADER_LEN {
        return Err(CoreError::Serialization(format!(
            "HPACK1 buffer too short: {} bytes",
            wire.len()
        )));
    }
    if &wire[0..6] != HPACK_MAGIC {
        return Err(CoreError::Serialization(
            "invalid HPACK1 magic header".to_string(),
        ));
    }
    let version = wire[6];
    if version != HPACK_VERSION {
        return Err(CoreError::Serialization(format!(
            "unsupported HPACK1 version: 0x{version:02x}"
        )));
    }
    let codec = wire[7];
    let entry_count = u32::from_be_bytes([wire[8], wire[9], wire[10], wire[11]]);
    let body = &wire[HPACK_HEADER_LEN..];

    let raw_stream = match codec {
        HPACK_CODEC_RAW => body.to_vec(),
        HPACK_CODEC_ZSTD => zstd::stream::decode_all(Cursor::new(body))?,
        other => {
            return Err(CoreError::Serialization(format!(
                "unsupported HPACK1 codec: 0x{other:02x}"
            )));
        }
    };

    // Reconstruct canonical uncompressed pack representation to verify PackHash.
    let mut canonical_uncompressed = Vec::with_capacity(HPACK_HEADER_LEN + raw_stream.len());
    canonical_uncompressed.extend_from_slice(HPACK_MAGIC);
    canonical_uncompressed.push(HPACK_VERSION);
    canonical_uncompressed.push(HPACK_CODEC_RAW);
    canonical_uncompressed.extend_from_slice(&entry_count.to_be_bytes());
    canonical_uncompressed.extend_from_slice(&raw_stream);

    let actual_pack_hash = hash_pack(&canonical_uncompressed);
    if let Some(expected) = expected_pack_hash {
        if &actual_pack_hash != expected {
            return Err(CoreError::CasCorrupt {
                expected: expected.to_string(),
                actual: actual_pack_hash.to_string(),
            });
        }
    }

    let mut entries = Vec::with_capacity(entry_count as usize);
    let mut cursor = 0usize;
    for idx in 0..entry_count {
        if cursor + HPACK_RECORD_HEADER_LEN > raw_stream.len() {
            return Err(CoreError::Serialization(format!(
                "HPACK1 truncated record header at index {idx}"
            )));
        }
        let kind = PackEntryKind::from_u8(raw_stream[cursor])?;
        let record_len = u32::from_be_bytes([
            raw_stream[cursor + 1],
            raw_stream[cursor + 2],
            raw_stream[cursor + 3],
            raw_stream[cursor + 4],
        ]) as usize;
        let mut expected_rec_bytes = [0u8; 32];
        expected_rec_bytes.copy_from_slice(&raw_stream[cursor + 5..cursor + 37]);
        let expected_rec_hash = ContentHash::from_bytes(expected_rec_bytes);
        cursor += HPACK_RECORD_HEADER_LEN;

        if cursor + record_len > raw_stream.len() {
            return Err(CoreError::Serialization(format!(
                "HPACK1 truncated record payload at index {idx}: need {record_len} bytes, have {}",
                raw_stream.len() - cursor
            )));
        }
        let payload = raw_stream[cursor..cursor + record_len].to_vec();
        cursor += record_len;

        // Verify EVERY record hash on read (§4.2).
        let actual_rec_hash = ContentHash::from_bytes(sha256_bytes(&payload));
        if actual_rec_hash != expected_rec_hash {
            return Err(CoreError::CasCorrupt {
                expected: expected_rec_hash.to_string(),
                actual: actual_rec_hash.to_string(),
            });
        }

        entries.push(PackEntry {
            kind,
            record_hash: expected_rec_hash,
            payload,
        });
    }

    if cursor != raw_stream.len() {
        return Err(CoreError::Serialization(format!(
            "HPACK1 trailing {} unexpected bytes after {entry_count} records",
            raw_stream.len() - cursor
        )));
    }

    Ok((actual_pack_hash, entries))
}

// ---------------------------------------------------------------------------
// LocalCasStore Implementation
// ---------------------------------------------------------------------------

/// Filesystem-backed local Content-Addressed Store implementing [`CasStore`].
///
/// Layout:
/// - `<root>/objects/chunks/<hash[0..2]>/<hash>.hchk`
/// - `<root>/objects/packs/<pack_hash[0..2]>/<pack_hash>.hpack`
#[derive(Debug, Clone)]
pub struct LocalCasStore {
    root_dir: PathBuf,
    zstd_level: i32,
}

impl LocalCasStore {
    /// Opens or initializes a local CAS store rooted at `root_dir` (e.g. `~/.huma/v2`).
    pub fn open(root_dir: impl AsRef<Path>) -> CoreResult<Self> {
        let root_dir = root_dir.as_ref().to_path_buf();
        fs::create_dir_all(root_dir.join("objects").join("chunks"))?;
        fs::create_dir_all(root_dir.join("objects").join("packs"))?;
        Ok(Self {
            root_dir,
            zstd_level: DEFAULT_ZSTD_LEVEL,
        })
    }

    /// Overrides the Zstd compression level used for newly written chunks.
    pub fn with_zstd_level(mut self, level: i32) -> Self {
        self.zstd_level = level;
        self
    }

    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    /// Resolves `<root>/objects/chunks/<hash[0..2]>/<hash>.hchk`, strictly validating `chunk_hash`.
    pub fn chunk_path(&self, chunk_hash: &str) -> CoreResult<PathBuf> {
        let parsed = ContentHash::parse(chunk_hash)?;
        Ok(self
            .root_dir
            .join("objects")
            .join("chunks")
            .join(parsed.prefix2())
            .join(format!("{}.hchk", parsed.as_str())))
    }

    /// Resolves `<root>/objects/packs/<pack_hash[0..2]>/<pack_hash>.hpack`, strictly validating `pack_hash`.
    pub fn pack_path(&self, pack_hash: &str) -> CoreResult<PathBuf> {
        let parsed = ContentHash::parse(pack_hash)?;
        Ok(self
            .root_dir
            .join("objects")
            .join("packs")
            .join(parsed.prefix2())
            .join(format!("{}.hpack", parsed.as_str())))
    }

    /// Stores a single raw chunk atomically (Zstd level 3 in `HCHK1` framing), skipping disk write
    /// idempotently if the chunk already exists.
    pub fn put_chunk_raw(&self, raw: &[u8]) -> CoreResult<ChunkWriteReceipt> {
        let chunk_hash = hash_chunk(raw);
        let path = self.chunk_path(chunk_hash.as_str())?;
        let raw_bytes = raw.len() as u64;

        if let Ok(meta) = fs::metadata(&path) {
            if meta.is_file() {
                return Ok(ChunkWriteReceipt {
                    chunk_hash,
                    raw_bytes,
                    wire_bytes: meta.len(),
                    newly_written: false,
                });
            }
        }

        let encoded = encode_hchk1(raw, self.zstd_level)?;
        let wire_bytes = encoded.len() as u64;
        let newly_written = atomic_write_immutable(&path, &encoded)?;

        Ok(ChunkWriteReceipt {
            chunk_hash,
            raw_bytes,
            wire_bytes,
            newly_written,
        })
    }

    /// Validates and stores an already-encoded chunk wire payload (for remote lazy hydration).
    pub fn put_chunk_wire(
        &self,
        expected_chunk_hash: &str,
        wire: &[u8],
    ) -> CoreResult<ChunkWriteReceipt> {
        let expected = ContentHash::parse(expected_chunk_hash)?;
        let raw = decode_hchk1(wire)?;
        let actual = hash_chunk(&raw);
        if actual != expected {
            return Err(CoreError::CasCorrupt {
                expected: expected.to_string(),
                actual: actual.to_string(),
            });
        }

        let path = self.chunk_path(expected.as_str())?;
        if let Ok(meta) = fs::metadata(&path) {
            if meta.is_file() {
                return Ok(ChunkWriteReceipt {
                    chunk_hash: expected,
                    raw_bytes: raw.len() as u64,
                    wire_bytes: meta.len(),
                    newly_written: false,
                });
            }
        }

        let newly_written = atomic_write_immutable(&path, wire)?;
        Ok(ChunkWriteReceipt {
            chunk_hash: expected,
            raw_bytes: raw.len() as u64,
            wire_bytes: wire.len() as u64,
            newly_written,
        })
    }

    /// Reads and verifies a single raw chunk from local CAS.
    ///
    /// Returns `Ok(None)` when the chunk is not cached locally (lazy hydration miss), and
    /// `Err(CoreError::CasCorrupt)` if the on-disk bytes fail domain-separated SHA-256 verification.
    pub fn read_chunk_raw(&self, chunk_hash: &str) -> CoreResult<Option<Vec<u8>>> {
        let expected = ContentHash::parse(chunk_hash)?;
        let path = self.chunk_path(expected.as_str())?;
        let wire = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(CoreError::Io(err)),
        };

        let raw = decode_hchk1(&wire)?;
        let actual = hash_chunk(&raw);
        if actual != expected {
            return Err(CoreError::CasCorrupt {
                expected: expected.to_string(),
                actual: actual.to_string(),
            });
        }

        Ok(Some(raw))
    }

    /// Reads the raw on-disk `.hchk` wire bytes without decompressing (useful for remote upload).
    pub fn read_chunk_wire(&self, chunk_hash: &str) -> CoreResult<Option<Vec<u8>>> {
        let path = self.chunk_path(chunk_hash)?;
        match fs::read(&path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(CoreError::Io(err)),
        }
    }

    /// Reads the raw on-disk `.hpack` wire bytes without decoding (useful for remote upload).
    pub fn read_pack_wire(&self, pack_hash: &str) -> CoreResult<Option<Vec<u8>>> {
        let path = self.pack_path(pack_hash)?;
        match fs::read(&path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(CoreError::Io(err)),
        }
    }

    /// Verifies and stores an already-encoded `.hpack` wire payload (for remote sync pull).
    pub fn put_pack_wire(&self, expected_pack_hash: &str, wire: &[u8]) -> CoreResult<PackReceipt> {
        let expected = ContentHash::parse(expected_pack_hash)?;
        let (_verified_hash, entries) = decode_hpack1(wire, Some(&expected))?;
        let path = self.pack_path(expected.as_str())?;
        let _ = atomic_write_immutable(&path, wire)?;

        let (_, _, raw_bytes) = encode_hpack1(&entries, HPACK_CODEC_RAW)?;
        Ok(PackReceipt {
            pack_hash: expected,
            entry_count: entries.len() as u32,
            raw_bytes,
            wire_bytes: wire.len() as u64,
        })
    }

    /// Chunks `raw` using FastCDC v2020 and returns detailed per-chunk receipts (including
    /// exact newly-written raw & wire byte counts for dedup tracking and `local_chunks` updates).
    pub fn put_blob_chunked_detailed(&self, raw: &[u8]) -> CoreResult<DetailedChunkedBlobReceipt> {
        let content_sha256 = ContentHash::from_bytes(sha256_bytes(raw));
        let ranges = fastcdc_chunk_ranges(raw);

        let mut chunks = Vec::with_capacity(ranges.len());
        let mut chunk_hashes = Vec::with_capacity(ranges.len());
        let mut total_wire_bytes = 0u64;
        let mut new_chunks_written = 0usize;
        let mut new_raw_bytes = 0u64;
        let mut new_wire_bytes = 0u64;

        for (offset, len) in ranges {
            let slice = &raw[offset..offset + len];
            let rec = self.put_chunk_raw(slice)?;
            total_wire_bytes += rec.wire_bytes;
            if rec.newly_written {
                new_chunks_written += 1;
                new_raw_bytes += rec.raw_bytes;
                new_wire_bytes += rec.wire_bytes;
            }
            chunk_hashes.push(rec.chunk_hash.clone());
            chunks.push(rec);
        }

        Ok(DetailedChunkedBlobReceipt {
            receipt: ChunkedBlobReceipt {
                content_sha256,
                total_raw_bytes: raw.len() as u64,
                total_wire_bytes,
                chunk_hashes,
                new_chunks_written,
            },
            chunks,
            new_raw_bytes,
            new_wire_bytes,
        })
    }

    /// Writes an `HPACK1` pack using an explicit codec (`HPACK_CODEC_RAW` or `HPACK_CODEC_ZSTD`).
    pub fn write_pack_with_codec(
        &self,
        entries: &[PackEntry],
        codec: u8,
    ) -> CoreResult<PackReceipt> {
        let (pack_hash, wire, raw_bytes) = encode_hpack1(entries, codec)?;
        let path = self.pack_path(pack_hash.as_str())?;
        let wire_bytes = if let Ok(meta) = fs::metadata(&path) {
            if meta.is_file() {
                meta.len()
            } else {
                atomic_write_immutable(&path, &wire)?;
                wire.len() as u64
            }
        } else {
            atomic_write_immutable(&path, &wire)?;
            wire.len() as u64
        };

        Ok(PackReceipt {
            pack_hash,
            entry_count: entries.len() as u32,
            raw_bytes,
            wire_bytes,
        })
    }

    /// Stores a blob via FastCDC content-addressed chunking, deduplicating identical bytes globally.
    pub fn store_blob(&self, raw: &[u8]) -> CoreResult<ChunkedBlobReceipt> {
        Ok(self.put_blob_chunked_detailed(raw)?.receipt)
    }

    /// Returns `true` if the pack file exists locally.
    pub fn has_pack(&self, pack_hash: &str) -> bool {
        self.pack_path(pack_hash)
            .map(|p| p.is_file())
            .unwrap_or(false)
    }
}

impl CasStore for LocalCasStore {
    fn put_blob_chunked(&self, raw: &[u8]) -> CoreResult<ChunkedBlobReceipt> {
        Ok(self.put_blob_chunked_detailed(raw)?.receipt)
    }

    fn read_blob_from_chunks(&self, chunk_hashes: &[String]) -> CoreResult<Option<Vec<u8>>> {
        if chunk_hashes.is_empty() {
            return Ok(Some(Vec::new()));
        }

        let mut out = Vec::new();
        for hash in chunk_hashes {
            let Some(chunk) = self.read_chunk_raw(hash)? else {
                return Ok(None);
            };
            out.extend_from_slice(&chunk);
        }
        Ok(Some(out))
    }

    fn has_chunk(&self, chunk_hash: &str) -> bool {
        self.chunk_path(chunk_hash)
            .map(|p| p.is_file())
            .unwrap_or(false)
    }

    fn write_pack(&self, entries: &[PackEntry]) -> CoreResult<PackReceipt> {
        self.write_pack_with_codec(entries, HPACK_CODEC_ZSTD)
    }

    fn read_pack(&self, pack_hash: &str) -> CoreResult<Option<Vec<PackEntry>>> {
        let expected = ContentHash::parse(pack_hash)?;
        let path = self.pack_path(expected.as_str())?;
        let wire = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(CoreError::Io(err)),
        };

        let (_verified, entries) = decode_hpack1(&wire, Some(&expected))?;
        Ok(Some(entries))
    }
}

/// Atomically writes `bytes` to an immutable content-addressed `dest` path via a same-directory
/// temp file and rename. Returns `Ok(true)` if newly written, `Ok(false)` if another writer raced
/// and created `dest` first.
fn atomic_write_immutable(dest: &Path, bytes: &[u8]) -> CoreResult<bool> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }

    let file_name = dest
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("obj");
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let tmp_path = dest.with_file_name(format!(".{file_name}.tmp-{pid}-{seq}"));

    if let Err(err) = fs::write(&tmp_path, bytes) {
        let _ = fs::remove_file(&tmp_path);
        return Err(CoreError::Io(err));
    }

    match fs::rename(&tmp_path, dest) {
        Ok(()) => Ok(true),
        Err(err) if dest.is_file() => {
            let _ = fs::remove_file(&tmp_path);
            let _ = err;
            Ok(false)
        }
        Err(err) => {
            let _ = fs::remove_file(&tmp_path);
            Err(CoreError::Io(err))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn small_and_empty_blobs_produce_single_chunk_and_dedup_idempotently() {
        let tmp = tempfile::tempdir().unwrap();
        let cas = LocalCasStore::open(tmp.path()).unwrap();

        // Empty file -> single chunk
        let empty = cas.put_blob_chunked(b"").unwrap();
        assert_eq!(empty.chunk_hashes.len(), 1);
        assert_eq!(empty.new_chunks_written, 1);
        assert_eq!(
            cas.read_blob_from_chunks(&[empty.chunk_hashes[0].to_string()])
                .unwrap(),
            Some(Vec::new())
        );

        // < 64 KiB file -> single chunk
        let small = vec![b'A'; 32 * 1024];
        let r1 = cas.put_blob_chunked(&small).unwrap();
        assert_eq!(r1.chunk_hashes.len(), 1);
        assert_eq!(r1.new_chunks_written, 1);
        assert!(cas.has_chunk(r1.chunk_hashes[0].as_str()));

        // Re-putting identical bytes skips rewrite idempotently
        let r2 = cas.put_blob_chunked(&small).unwrap();
        assert_eq!(r2.chunk_hashes, r1.chunk_hashes);
        assert_eq!(r2.new_chunks_written, 0);

        let chunk_hashes: Vec<String> = r1.chunk_hashes.iter().map(ToString::to_string).collect();
        let roundtrip = cas.read_blob_from_chunks(&chunk_hashes).unwrap().unwrap();
        assert_eq!(roundtrip, small);
    }

    #[test]
    fn multi_chunk_blob_round_trips_and_detects_corruption() {
        let tmp = tempfile::tempdir().unwrap();
        let cas = LocalCasStore::open(tmp.path()).unwrap();

        // Deterministic pseudo-random 2 MiB buffer so FastCDC finds natural cut points
        let mut buf = vec![0u8; 2 * 1024 * 1024];
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        for b in &mut buf {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            *b = (state & 0xFF) as u8;
        }

        let receipt = cas.put_blob_chunked(&buf).unwrap();
        assert!(receipt.chunk_hashes.len() >= 2);
        assert_eq!(receipt.total_raw_bytes, buf.len() as u64);

        let hashes: Vec<String> = receipt
            .chunk_hashes
            .iter()
            .map(ToString::to_string)
            .collect();
        let restored = cas.read_blob_from_chunks(&hashes).unwrap().unwrap();
        assert_eq!(restored, buf);

        // Tamper with a stored chunk on disk -> must fail with CasCorrupt (or Serialization on bad frame)
        let first_path = cas.chunk_path(&hashes[0]).unwrap();
        let raw_chunk = cas.read_chunk_raw(&hashes[0]).unwrap().unwrap();
        let mut tampered_raw = raw_chunk.clone();
        tampered_raw[0] ^= 0xFF;
        let tampered_wire = encode_hchk1(&tampered_raw, DEFAULT_ZSTD_LEVEL).unwrap();
        fs::write(&first_path, tampered_wire).unwrap();

        let err = cas.read_chunk_raw(&hashes[0]).unwrap_err();
        assert!(matches!(err, CoreError::CasCorrupt { .. }), "got {err:?}");
    }

    #[test]
    fn chunk_and_pack_paths_reject_traversal_and_missing_returns_none() {
        let tmp = tempfile::tempdir().unwrap();
        let cas = LocalCasStore::open(tmp.path()).unwrap();

        assert!(cas.chunk_path("../etc/passwd").is_err());
        assert!(cas.pack_path("not-a-hash").is_err());
        assert!(!cas.has_chunk("../etc/passwd"));

        let missing = hash_chunk(b"never-written");
        assert!(!cas.has_chunk(missing.as_str()));
        assert_eq!(cas.read_chunk_raw(missing.as_str()).unwrap(), None);
        assert_eq!(
            cas.read_blob_from_chunks(&[missing.to_string()]).unwrap(),
            None
        );
    }

    #[test]
    fn hpack1_raw_and_zstd_round_trip_and_verify_every_record_hash() {
        let tmp = tempfile::tempdir().unwrap();
        let cas = LocalCasStore::open(tmp.path()).unwrap();

        let e1 = pack_entry_from_serializable(
            PackEntryKind::TurnObject,
            &json!({"b": 1, "a": "hello"}),
        )
        .unwrap();
        let e2 = pack_entry_from_serializable(
            PackEntryKind::SnapshotObject,
            &json!({"snapshot": true, "count": 42}),
        )
        .unwrap();
        let e3 = pack_entry_from_serializable(
            PackEntryKind::SynthesizeNote,
            &json!({"summary": "merged heads"}),
        )
        .unwrap();

        let entries = vec![e1.clone(), e2.clone(), e3.clone()];
        let (hash_raw, wire_raw, raw_len_1) = encode_hpack1(&entries, HPACK_CODEC_RAW).unwrap();
        let (hash_zstd, wire_zstd, raw_len_2) = encode_hpack1(&entries, HPACK_CODEC_ZSTD).unwrap();

        // PackHash is deterministic and identical across Raw and Zstd codecs!
        assert_eq!(hash_raw, hash_zstd);
        assert_eq!(raw_len_1, raw_len_2);
        assert_eq!(&wire_raw[0..6], HPACK_MAGIC);
        assert_eq!(wire_raw[6], HPACK_VERSION);
        assert_eq!(wire_raw[7], HPACK_CODEC_RAW);
        assert_eq!(wire_zstd[7], HPACK_CODEC_ZSTD);

        // Decode both
        let (dec_h1, dec_e1) = decode_hpack1(&wire_raw, Some(&hash_raw)).unwrap();
        let (dec_h2, dec_e2) = decode_hpack1(&wire_zstd, Some(&hash_zstd)).unwrap();
        assert_eq!(dec_h1, hash_raw);
        assert_eq!(dec_h2, hash_zstd);
        assert_eq!(dec_e1, entries);
        assert_eq!(dec_e2, entries);

        // Persist through CasStore trait
        let receipt = cas.write_pack(&entries).unwrap();
        assert_eq!(receipt.pack_hash, hash_zstd);
        assert_eq!(receipt.entry_count, 3);
        assert!(cas.has_pack(receipt.pack_hash.as_str()));

        let read_back = cas
            .read_pack(receipt.pack_hash.as_str())
            .unwrap()
            .unwrap();
        assert_eq!(read_back, entries);

        // Tampering 1 byte of a record payload in a Raw pack fails record hash check even without expected_pack_hash!
        let mut tampered = wire_raw.clone();
        let last = tampered.len() - 2;
        tampered[last] ^= 0x01;
        let err = decode_hpack1(&tampered, None).unwrap_err();
        assert!(matches!(err, CoreError::CasCorrupt { .. }), "got {err:?}");

        // Providing wrong expected pack hash also fails with CasCorrupt
        let wrong_hash = hash_pack(b"different");
        let err2 = decode_hpack1(&wire_zstd, Some(&wrong_hash)).unwrap_err();
        assert!(matches!(err2, CoreError::CasCorrupt { .. }), "got {err2:?}");

        // Writing a PackEntry with mismatched record_hash is rejected immediately
        let mut bad_entry = e1;
        bad_entry.payload.push(b' ');
        assert!(matches!(
            cas.write_pack(&[bad_entry]),
            Err(CoreError::CasCorrupt { .. })
        ));
    }
}
