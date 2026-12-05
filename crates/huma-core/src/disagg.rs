//! Semantic Turn content disaggregation & lossless rehydration (Huma v2.1.0 Plan C).
//!
//! Large code blocks (` ```...``` `) and contiguous text blocks `>= TURN_BLOB_THRESHOLD_BYTES`
//! (4 KiB) are externalized ONCE into content-addressed CAS chunks (`.hchk`) and replaced ONLY
//! in the wire `TurnObject` written inside `HPACK1` packs with compact deterministic tokens:
//!
//! ```text
//! <<HUMA_BLOB:<64_lowercase_hex_chunk_hash>:<utf8_byte_len>>>
//! ```
//!
//! Local SQLite `turns.content_text` and `fts_turns` ALWAYS store the full original sanitized text
//! so local FTS5 search stays `< 5 ms`, while remote replay in [`crate::wal::apply_hwal_segment_with_cas`]
//! rehydrates tokens back into exact byte-for-byte original UTF-8 text.

use crate::db::LocalChunkRecord;
use crate::error::{CoreError, CoreResult};
use crate::hash::sha256_bytes;
use crate::ids::ContentHash;
use crate::traits::{CasStore, FASTCDC_MIN_SIZE};
use std::collections::BTreeSet;

/// Minimum UTF-8 byte length for externalizing a Markdown fenced code block or contiguous text
/// block into a globally content-deduplicated CAS blob.
pub const TURN_BLOB_THRESHOLD_BYTES: usize = 4096;

/// Prefix of an inline disaggregated Turn blob placeholder token.
pub const TURN_BLOB_TOKEN_PREFIX: &str = "<<HUMA_BLOB:";

/// Suffix of an inline disaggregated Turn blob placeholder token.
pub const TURN_BLOB_TOKEN_SUFFIX: &str = ">>";

/// Maximum UTF-8 byte size of a single Turn blob slice so `put_blob_chunked` always produces a
/// single deterministic FastCDC chunk directly addressable by the token hash.
const MAX_SINGLE_CHUNK_SLICE_BYTES: usize = FASTCDC_MIN_SIZE as usize;

/// Metadata for one externalized Turn content block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisaggBlobRef {
    /// Raw UTF-8 SHA-256 of the entire externalized block.
    pub blob_sha256: ContentHash,
    /// Ordered CAS chunk hashes backing this block (1 chunk for blocks `<= 64 KiB`).
    pub chunk_hashes: Vec<ContentHash>,
    /// Uncompressed UTF-8 byte length of the externalized block.
    pub raw_bytes: u64,
    /// Compressed wire bytes in CAS across the backing chunk(s).
    pub wire_bytes: u64,
}

/// Output of [`disaggregate_turn_content`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisaggResult {
    /// Compact wire text suitable for `HPACK1` serialization (unchanged when no blocks met threshold).
    pub wire_text: String,
    /// Externalized block references `(blob_sha256, chunk_hashes)` in appearance order.
    pub blobs: Vec<DisaggBlobRef>,
    /// Deduplicated CAS chunk hashes required to rehydrate `wire_text` on remote devices.
    pub turn_blob_chunks: Vec<ContentHash>,
    /// `local_chunks` metadata records for every stored Turn blob chunk.
    pub chunk_records: Vec<LocalChunkRecord>,
    /// Number of semantic blocks externalized from `text`.
    pub blobs_extracted: usize,
    /// Total original UTF-8 bytes replaced by `<<HUMA_BLOB:...>>` tokens.
    pub bytes_externalized: usize,
}

/// Disaggregates fenced Markdown code blocks (` ```...``` `) and large contiguous text blocks
/// `>= TURN_BLOB_THRESHOLD_BYTES` from `text` into content-deduplicated CAS chunks.
///
/// Accepts `&LocalCasStore` (via unsized coercion) or any `&dyn CasStore`.
pub fn disaggregate_turn_content(
    text: &str,
    cas: &dyn CasStore,
    now_iso: &str,
) -> CoreResult<DisaggResult> {
    if text.len() < TURN_BLOB_THRESHOLD_BYTES {
        return Ok(DisaggResult {
            wire_text: text.to_string(),
            blobs: Vec::new(),
            turn_blob_chunks: Vec::new(),
            chunk_records: Vec::new(),
            blobs_extracted: 0,
            bytes_externalized: 0,
        });
    }

    let target_spans = find_disaggregation_spans(text);
    if target_spans.is_empty() {
        return Ok(DisaggResult {
            wire_text: text.to_string(),
            blobs: Vec::new(),
            turn_blob_chunks: Vec::new(),
            chunk_records: Vec::new(),
            blobs_extracted: 0,
            bytes_externalized: 0,
        });
    }

    let mut wire_text = String::with_capacity(text.len().min(4096));
    let mut blobs = Vec::with_capacity(target_spans.len());
    let mut turn_blob_chunk_set: BTreeSet<ContentHash> = BTreeSet::new();
    let mut chunk_records = Vec::new();
    let mut bytes_externalized = 0usize;
    let mut cursor = 0usize;

    for (start, end) in target_spans {
        wire_text.push_str(&text[cursor..start]);
        let block = &text[start..end];
        let blob_sha256 = ContentHash::from_bytes(sha256_bytes(block.as_bytes()));

        let slices = split_utf8_single_chunk_slices(block, MAX_SINGLE_CHUNK_SLICE_BYTES);
        let mut block_chunks = Vec::with_capacity(slices.len());
        let mut block_wire_bytes = 0u64;

        for slice in slices {
            let receipt = cas.store_blob(slice.as_bytes())?;
            let chunk_hash = receipt
                .chunk_hashes
                .first()
                .cloned()
                .ok_or_else(|| {
                    CoreError::Other("CAS store_blob returned zero chunk hashes".to_string())
                })?;

            // Emit deterministic compact token directly addressable via `cas.read_blob_from_chunks`.
            wire_text.push_str(TURN_BLOB_TOKEN_PREFIX);
            wire_text.push_str(chunk_hash.as_str());
            wire_text.push(':');
            wire_text.push_str(&slice.len().to_string());
            wire_text.push_str(TURN_BLOB_TOKEN_SUFFIX);

            if turn_blob_chunk_set.insert(chunk_hash.clone()) {
                chunk_records.push(LocalChunkRecord {
                    chunk_hash: chunk_hash.clone(),
                    raw_bytes: receipt.total_raw_bytes,
                    wire_bytes: receipt.total_wire_bytes,
                    cached_locally: true,
                    last_accessed_at: now_iso.to_string(),
                    created_at: now_iso.to_string(),
                });
            }
            block_wire_bytes = block_wire_bytes.saturating_add(receipt.total_wire_bytes);
            block_chunks.push(chunk_hash);
        }

        bytes_externalized += block.len();
        blobs.push(DisaggBlobRef {
            blob_sha256,
            chunk_hashes: block_chunks,
            raw_bytes: block.len() as u64,
            wire_bytes: block_wire_bytes,
        });
        cursor = end;
    }

    wire_text.push_str(&text[cursor..]);

    Ok(DisaggResult {
        wire_text,
        blobs_extracted: blobs.len(),
        blobs,
        turn_blob_chunks: turn_blob_chunk_set.into_iter().collect(),
        chunk_records,
        bytes_externalized,
    })
}

/// Restores disaggregated `<<HUMA_BLOB:<sha256_64hex>:<byte_len>>>` tokens in `wire_text` back
/// into exact original UTF-8 text using `cas`.
///
/// Returns `(restored_text, all_blobs_present)`:
/// - When all referenced blobs are present in `cas`, `all_blobs_present == true` and
///   `restored_text` is byte-for-byte identical to the original content.
/// - When any blob is not yet cached locally, `all_blobs_present == false` and the token is
///   preserved verbatim as a readable, re-rehydratable placeholder rather than failing.
/// - Corrupt blobs (hash or byte-length mismatch, or invalid UTF-8) return an error.
pub fn rehydrate_turn_content(wire_text: &str, cas: &dyn CasStore) -> CoreResult<(String, bool)> {
    if !wire_text.contains(TURN_BLOB_TOKEN_PREFIX) {
        return Ok((wire_text.to_string(), true));
    }

    let mut out = String::with_capacity(wire_text.len());
    let mut all_present = true;
    let mut cursor = 0usize;

    while let Some(rel_pos) = wire_text[cursor..].find(TURN_BLOB_TOKEN_PREFIX) {
        let pos = cursor + rel_pos;
        out.push_str(&wire_text[cursor..pos]);

        if let Some((hash, expected_len, token_end)) = parse_token_at(wire_text, pos) {
            let chunk_key = hash.as_str().to_string();
            match cas.read_blob_from_chunks(&[chunk_key])? {
                Some(bytes) => {
                    if bytes.len() != expected_len {
                        return Err(CoreError::CasCorrupt {
                            expected: format!("{} bytes for blob {}", expected_len, hash),
                            actual: format!("{} bytes", bytes.len()),
                        });
                    }
                    let restored = String::from_utf8(bytes).map_err(|e| {
                        CoreError::Serialization(format!(
                            "disaggregated turn blob '{}' is not valid UTF-8: {e}",
                            hash
                        ))
                    })?;
                    out.push_str(&restored);
                }
                None => {
                    all_present = false;
                    out.push_str(&wire_text[pos..token_end]);
                }
            }
            cursor = token_end;
        } else {
            // Literal prefix not forming a valid token -> copy verbatim and keep scanning.
            let next = pos + TURN_BLOB_TOKEN_PREFIX.len();
            out.push_str(&wire_text[pos..next]);
            cursor = next;
        }
    }

    out.push_str(&wire_text[cursor..]);
    Ok((out, all_present))
}

/// Extracts all valid `<<HUMA_BLOB:<hash>:<len>>>` chunk hashes referenced inside `wire_text`.
///
/// Used by local storage coalescing to guarantee Turn blob `.hchk` chunks referenced by surviving
/// `.hpack` files are never mistakenly pruned as orphans.
pub fn extract_turn_blob_hashes(wire_text: &str) -> Vec<ContentHash> {
    if !wire_text.contains(TURN_BLOB_TOKEN_PREFIX) {
        return Vec::new();
    }

    let mut hashes = BTreeSet::new();
    let mut cursor = 0usize;
    while let Some(rel_pos) = wire_text[cursor..].find(TURN_BLOB_TOKEN_PREFIX) {
        let pos = cursor + rel_pos;
        if let Some((hash, _len, token_end)) = parse_token_at(wire_text, pos) {
            hashes.insert(hash);
            cursor = token_end;
        } else {
            cursor = pos + TURN_BLOB_TOKEN_PREFIX.len();
        }
    }
    hashes.into_iter().collect()
}

// ---------------------------------------------------------------------------
// Internal Parsing & UTF-8 Splitting Helpers
// ---------------------------------------------------------------------------

/// Parses `<<HUMA_BLOB:<64hex>:<byte_len>>>` starting at byte offset `start`.
fn parse_token_at(s: &str, start: usize) -> Option<(ContentHash, usize, usize)> {
    let rest = s.get(start..)?.strip_prefix(TURN_BLOB_TOKEN_PREFIX)?;
    let hash_str = rest.get(..64)?;
    if rest.as_bytes().get(64) != Some(&b':') {
        return None;
    }
    let after_colon = &rest[65..];
    let suffix_pos = after_colon.find(TURN_BLOB_TOKEN_SUFFIX)?;
    let len_str = &after_colon[..suffix_pos];
    if len_str.is_empty() || !len_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let expected_len: usize = len_str.parse().ok()?;
    let hash = ContentHash::parse(hash_str).ok()?;
    let token_end = start
        + TURN_BLOB_TOKEN_PREFIX.len()
        + 64
        + 1
        + suffix_pos
        + TURN_BLOB_TOKEN_SUFFIX.len();
    Some((hash, expected_len, token_end))
}

/// Identifies disjoint, ascending byte spans `(start, end)` to externalize from `text`.
///
/// 1. Parses balanced fenced Markdown code blocks (` ```...``` `) and marks inner bodies
///    `>= TURN_BLOB_THRESHOLD_BYTES`.
/// 2. Marks any non-fenced contiguous gap `>= TURN_BLOB_THRESHOLD_BYTES`.
/// 3. If no individual span reached the threshold but total `text.len() >= TURN_BLOB_THRESHOLD_BYTES`,
///    marks the full text `(0, text.len())`.
fn find_disaggregation_spans(text: &str) -> Vec<(usize, usize)> {
    struct FencedBlock {
        outer_start: usize,
        outer_end: usize,
        body_start: usize,
        body_end: usize,
    }

    let mut large_fenced: Vec<FencedBlock> = Vec::new();
    let mut open_fence: Option<(usize, usize, usize)> = None; // (ticks, outer_start, body_start)

    let bytes = text.as_bytes();
    let mut line_start = 0usize;

    while line_start < bytes.len() {
        let nl_rel = bytes[line_start..].iter().position(|&b| b == b'\n');
        let line_end_with_eol = match nl_rel {
            Some(off) => line_start + off + 1,
            None => bytes.len(),
        };
        let line_end_no_eol = match nl_rel {
            Some(off) => {
                let raw_end = line_start + off;
                if raw_end > line_start && bytes[raw_end - 1] == b'\r' {
                    raw_end - 1
                } else {
                    raw_end
                }
            }
            None => bytes.len(),
        };
        let line = &text[line_start..line_end_no_eol];
        let trimmed_start = line.trim_start_matches([' ', '\t']);

        if let Some((open_ticks, outer_start, body_start)) = open_fence {
            let close_ticks = trimmed_start.bytes().take_while(|&b| b == b'`').count();
            if close_ticks >= open_ticks
                && trimmed_start[close_ticks..]
                    .bytes()
                    .all(|b| b == b' ' || b == b'\t')
            {
                let body_end = line_start;
                if body_end > body_start && (body_end - body_start) >= TURN_BLOB_THRESHOLD_BYTES {
                    large_fenced.push(FencedBlock {
                        outer_start,
                        outer_end: line_end_with_eol,
                        body_start,
                        body_end,
                    });
                }
                open_fence = None;
            }
        } else {
            let open_ticks = trimmed_start.bytes().take_while(|&b| b == b'`').count();
            if open_ticks >= 3 && !trimmed_start[open_ticks..].contains('`') {
                open_fence = Some((open_ticks, line_start, line_end_with_eol));
            }
        }

        line_start = line_end_with_eol;
    }

    let mut spans: Vec<(usize, usize)> = Vec::new();
    let mut gap_cursor = 0usize;

    for fb in &large_fenced {
        if fb.outer_start > gap_cursor && (fb.outer_start - gap_cursor) >= TURN_BLOB_THRESHOLD_BYTES
        {
            spans.push((gap_cursor, fb.outer_start));
        }
        spans.push((fb.body_start, fb.body_end));
        gap_cursor = fb.outer_end;
    }

    if text.len() > gap_cursor && (text.len() - gap_cursor) >= TURN_BLOB_THRESHOLD_BYTES {
        spans.push((gap_cursor, text.len()));
    }

    if spans.is_empty() && text.len() >= TURN_BLOB_THRESHOLD_BYTES {
        spans.push((0, text.len()));
    }

    spans
}

/// Splits `s` into valid UTF-8 slices of at most `max_bytes`, preferring newline boundaries so
/// each slice hashes to a single FastCDC chunk while preserving cross-session deduplication.
fn split_utf8_single_chunk_slices(s: &str, max_bytes: usize) -> Vec<&str> {
    if s.len() <= max_bytes {
        return vec![s];
    }

    let mut out = Vec::new();
    let mut start = 0usize;
    while start < s.len() {
        let remaining = s.len() - start;
        if remaining <= max_bytes {
            out.push(&s[start..]);
            break;
        }
        let mut cut = start + max_bytes;
        while cut > start && !s.is_char_boundary(cut) {
            cut -= 1;
        }
        if cut == start {
            // Defensive fallback for pathological tiny max_bytes smaller than one UTF-8 char
            // (e.g. 0..=3 bytes on a 4-byte emoji) so forward progress is always guaranteed.
            let ch_len = s[start..].chars().next().map(char::len_utf8).unwrap_or(1);
            cut = start + ch_len;
        } else {
            // Prefer breaking immediately after a newline within the second half of the window.
            let mut search_floor = start + (max_bytes / 2);
            while search_floor < cut && !s.is_char_boundary(search_floor) {
                search_floor += 1;
            }
            if search_floor < cut {
                if let Some(rel_nl) = s[search_floor..cut].rfind('\n') {
                    let nl_cut = search_floor + rel_nl + 1;
                    debug_assert!(nl_cut <= cut && s.is_char_boundary(nl_cut));
                    cut = nl_cut;
                }
            }
        }
        out.push(&s[start..cut]);
        start = cut;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cas::LocalCasStore;

    #[test]
    fn short_text_bypasses_disaggregation_unchanged() {
        let tmp = tempfile::tempdir().unwrap();
        let cas = LocalCasStore::open(tmp.path()).unwrap();

        let text = "Hello world\n```rust\nfn main() {}\n```\n";
        let res = disaggregate_turn_content(text, &cas, "2026-12-04T00:00:00Z").unwrap();
        assert_eq!(res.wire_text, text);
        assert_eq!(res.blobs_extracted, 0);
        assert_eq!(res.bytes_externalized, 0);
        assert!(res.turn_blob_chunks.is_empty());

        let (restored, all_ok) = rehydrate_turn_content(&res.wire_text, &cas).unwrap();
        assert!(all_ok);
        assert_eq!(restored, text);
    }

    #[test]
    fn fenced_code_block_deduplicates_globally_and_restores_byte_for_byte() {
        let tmp = tempfile::tempdir().unwrap();
        let cas = LocalCasStore::open(tmp.path()).unwrap();

        let code_body: String = (0..600)
            .map(|i| format!("pub fn compute_metric_{i:04}(x: u64) -> u64 {{ x.wrapping_mul({i}) ^ 0x5A5A }}\n"))
            .collect();
        assert!(code_body.len() > 32 * 1024);

        let mut total_raw_bytes = 0usize;
        let mut total_wire_pack_text = 0usize;
        let mut unique_chunks = BTreeSet::new();
        let mut wire_copies = Vec::new();
        let mut originals = Vec::new();

        for s in 0..30 {
            let turn = format!(
                "Session #{s:02} review request:\n```rust\n{code_body}```\nPlease optimize hot loop {s}."
            );
            total_raw_bytes += turn.len();
            let res = disaggregate_turn_content(&turn, &cas, "2026-12-04T00:00:00Z").unwrap();
            assert_eq!(res.blobs_extracted, 1);
            assert!(res.wire_text.contains(TURN_BLOB_TOKEN_PREFIX));
            assert!(res.wire_text.len() < 300);
            total_wire_pack_text += res.wire_text.len();
            for ch in &res.turn_blob_chunks {
                unique_chunks.insert(ch.clone());
            }
            wire_copies.push(res.wire_text);
            originals.push(turn);
        }

        // Exact same 32+ KiB code body stored ONCE across all 30 sessions!
        assert_eq!(unique_chunks.len(), 1);
        let single_chunk_wire_len = cas
            .read_chunk_wire(unique_chunks.iter().next().unwrap().as_str())
            .unwrap()
            .unwrap()
            .len();
        let total_wire = total_wire_pack_text + single_chunk_wire_len;
        let reduction_ratio = 1.0 - (total_wire as f64 / total_raw_bytes as f64);
        assert!(
            reduction_ratio > 0.85,
            "expected >85% wire savings across 30 sessions, got {:.2}% (raw={}, wire={})",
            reduction_ratio * 100.0,
            total_raw_bytes,
            total_wire
        );

        // Every single session restores byte-for-byte identical UTF-8 text!
        for (orig, wire) in originals.iter().zip(wire_copies.iter()) {
            let (restored, all_present) = rehydrate_turn_content(wire, &cas).unwrap();
            assert!(all_present);
            assert_eq!(&restored, orig);
        }

        // Missing blob in an empty CAS preserves readable placeholder without failing
        let empty_cas = LocalCasStore::open(tmp.path().join("empty")).unwrap();
        let (partial, all_present) = rehydrate_turn_content(&wire_copies[0], &empty_cas).unwrap();
        assert!(!all_present);
        assert!(partial.contains(TURN_BLOB_TOKEN_PREFIX));
        assert!(partial.contains("Session #00 review request:"));
    }

    #[test]
    fn handles_large_unfenced_and_multi_slice_unicode_blocks_losslessly() {
        let tmp = tempfile::tempdir().unwrap();
        let cas = LocalCasStore::open(tmp.path()).unwrap();

        // > 90 KiB UTF-8 Chinese + ASCII unfenced log (forces multi-slice <= 64 KiB splitting)
        let huge_text: String = (0..1800)
            .map(|i| format!("日志第 {i:04} 行: 处理多端增量同步与内容去重流水线 payload=0x{i:08x}\n"))
            .collect();
        assert!(huge_text.len() > 90 * 1024);

        let res = disaggregate_turn_content(&huge_text, &cas, "2026-12-04T00:00:00Z").unwrap();
        assert_eq!(res.blobs_extracted, 1);
        assert!(res.turn_blob_chunks.len() >= 2);
        assert_eq!(extract_turn_blob_hashes(&res.wire_text), res.turn_blob_chunks);

        let (restored, all_present) = rehydrate_turn_content(&res.wire_text, &cas).unwrap();
        assert!(all_present);
        assert_eq!(restored, huge_text);
    }

    #[test]
    fn split_utf8_aligns_search_floor_inside_multibyte_cjk_and_emoji() {
        let max_bytes = MAX_SINGLE_CHUNK_SLICE_BYTES; // 65536 -> half = 32768
        let half = max_bytes / 2;

        // 1. > 64 KiB pure 3-byte CJK ('是' and '）') with padding so `start + max_bytes / 2`
        //    deterministically lands at byte offsets +0, +1, and +2 inside 3-byte UTF-8 chars,
        //    both with and without newlines in the second half.
        for ch in ['是', '）'] {
            for pad in 0..3usize {
                for with_newline in [false, true] {
                    let mut s = "x".repeat(pad);
                    // Fill > 80 KiB of 3-byte CJK characters.
                    while s.len() < 80 * 1024 {
                        s.push(ch);
                    }
                    if with_newline {
                        // Insert a newline in the second half of the first 64 KiB window.
                        let mut nl_idx = half + 1024;
                        while !s.is_char_boundary(nl_idx) {
                            nl_idx += 1;
                        }
                        s.insert(nl_idx, '\n');
                    }

                    // Verify `half` genuinely hits mid-character for the two misaligned phases.
                    // 32768 % 3 == 2, so pad == 0 -> offset +2, pad == 1 -> offset +1, pad == 2 -> boundary.
                    if pad != 2 {
                        assert!(
                            !s.is_char_boundary(half),
                            "expected half={half} to be mid-char for pad={pad}, ch={ch}"
                        );
                    }

                    let slices = split_utf8_single_chunk_slices(&s, max_bytes);
                    assert!(slices.len() >= 2);
                    assert_eq!(slices.concat(), s);
                    for slice in &slices {
                        assert!(!slice.is_empty());
                        assert!(
                            slice.len() <= max_bytes,
                            "slice len {} exceeded max_bytes {}",
                            slice.len(),
                            max_bytes
                        );
                    }
                    if with_newline {
                        assert!(
                            slices[0].ends_with('\n'),
                            "expected first slice to break on second-half newline (pad={pad}, ch={ch})"
                        );
                    }
                }
            }
        }

        // 2. > 64 KiB 4-byte emoji ('🦀') hitting all 4 intra-character byte phases (+0..+3).
        for pad in 0..4usize {
            let mut s = "a".repeat(pad);
            while s.len() < 80 * 1024 {
                s.push('🦀');
            }
            if pad != 0 {
                assert!(!s.is_char_boundary(half));
            }
            let slices = split_utf8_single_chunk_slices(&s, max_bytes);
            assert!(slices.len() >= 2);
            assert_eq!(slices.concat(), s);
            for slice in &slices {
                assert!(!slice.is_empty());
                assert!(slice.len() <= max_bytes);
            }
        }

        // 3. > 240 KiB mixed CJK ('是'/'）') + 4-byte emoji with periodic newlines (reproducing
        //    the 240 KiB multi-chunk WorkBuddy turn pattern where later chunks' `start + half`
        //    also lands mid-character) + full disaggregate/rehydrate CAS round-trip.
        let mut huge_240k = String::with_capacity(256 * 1024);
        let mut i = 0usize;
        while huge_240k.len() < 245 * 1024 {
            huge_240k.push_str(&format!(
                "第{i:04}段：这是一个超长中文推理段落（包含括号）与表情🦀🔥测试"
            ));
            if i % 40 == 39 {
                huge_240k.push('\n');
            }
            i += 1;
        }
        assert!(huge_240k.len() > 240 * 1024);

        let slices = split_utf8_single_chunk_slices(&huge_240k, max_bytes);
        assert!(slices.len() >= 4);
        assert_eq!(slices.concat(), huge_240k);
        let mut hit_unaligned_midpoint = false;
        let mut offset = 0usize;
        for slice in &slices {
            assert!(!slice.is_empty());
            assert!(slice.len() <= max_bytes);
            if huge_240k.len() - offset > max_bytes && !huge_240k.is_char_boundary(offset + half) {
                hit_unaligned_midpoint = true;
            }
            offset += slice.len();
        }
        assert!(
            hit_unaligned_midpoint,
            "expected at least one 64 KiB chunk midpoint in huge_240k to land mid-character"
        );

        let tmp = tempfile::tempdir().unwrap();
        let cas = LocalCasStore::open(tmp.path()).unwrap();
        let res = disaggregate_turn_content(&huge_240k, &cas, "2026-12-05T00:00:00Z").unwrap();
        assert_eq!(res.blobs_extracted, 1);
        assert_eq!(res.blobs[0].chunk_hashes.len(), slices.len());
        assert!(res.turn_blob_chunks.len() >= 4);
        let (restored, all_present) = rehydrate_turn_content(&res.wire_text, &cas).unwrap();
        assert!(all_present);
        assert_eq!(restored, huge_240k);
    }

    #[test]
    fn split_utf8_tiny_max_bytes_on_multibyte_chars_never_panics_or_loops() {
        let samples = [
            "",
            "🦀",
            "🦀🔥🎉🚀",
            "是）中文测试",
            "a🦀b是）\nc🦀\n🔥",
            "\n🦀\n",
            "éñü",
        ];

        for sample in samples {
            for max_bytes in 0..=8usize {
                let slices = split_utf8_single_chunk_slices(sample, max_bytes);
                assert_eq!(
                    slices.concat(),
                    sample,
                    "round-trip mismatch for sample={sample:?}, max_bytes={max_bytes}"
                );
                if !sample.is_empty() {
                    for slice in &slices {
                        assert!(!slice.is_empty());
                        if max_bytes >= 4 {
                            assert!(
                                slice.len() <= max_bytes,
                                "slice {slice:?} ({} bytes) exceeded max_bytes={max_bytes}",
                                slice.len()
                            );
                        } else {
                            assert!(
                                slice.len() <= max_bytes || slice.chars().count() == 1,
                                "tiny max_bytes={max_bytes} produced multi-char oversized slice {slice:?}"
                            );
                        }
                    }
                }
            }
        }
    }
}
