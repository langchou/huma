//! Lossless local snapshot coalescing, redundant outbox pruning, and orphan CAS cleanup
//! (Huma v2.1.0 Plan C).
//!
//! Guarantees 100% preservation of:
//! - Every `turns` row and every `.hpack` file referenced by any `turns` row
//! - Every current `session_heads.head_snapshot_hash`
//! - Every `SnapshotKind::{Checkpoint, Fork, Synthesize}` (and named checkpoint) snapshot
//! - Every fork/branch parent snapshot in the snapshot DAG
//! - Every pending `HeadAdvance` outbox event carrying un-uploaded `turns` packs
//! - Every `.hchk` chunk referenced by surviving `snapshot_artifacts`, pending `outbox_events`,
//!   or disaggregated `<<HUMA_BLOB:...>>` tokens inside surviving `.hpack` batches

use crate::cas::LocalCasStore;
use crate::db::V2Database;
use crate::disagg::extract_turn_blob_hashes;
use crate::error::CoreResult;
use crate::ids::ContentHash;
use crate::ingest::{canonical_artifact_signatures, ArtifactSignature};
use crate::model::{ArtifactEntry, HwalEventPayload, SnapshotKind, TurnObject};
use crate::traits::{CasStore, PackEntryKind};
use chrono::{DateTime, Duration, Utc};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::str::FromStr;

/// Default retention window (in hours) for non-duplicate linear-chain intermediate snapshots.
pub const DEFAULT_KEEP_RECENT_HOURS: u64 = 24;

const fn default_keep_recent_hours() -> u64 {
    DEFAULT_KEEP_RECENT_HOURS
}

const fn default_prune_orphan_cas() -> bool {
    true
}

/// Configuration options for [`coalesce_local_storage`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalCoalesceOptions {
    /// When `true`, computes exact counts and reclaimable bytes without modifying SQLite or disk.
    #[serde(default)]
    pub dry_run: bool,
    /// Preserve distinct-state intermediate `Auto`/`HeadLatest` snapshots newer than this many hours
    /// (default: `24`). Identical-state duplicate snapshots are ALWAYS folded regardless of age.
    #[serde(default = "default_keep_recent_hours")]
    pub keep_recent_hours: u64,
    /// When `true` (default), scan and remove `.hpack` / `.hchk` files referenced by zero surviving
    /// `snapshots`, `turns`, `snapshot_artifacts`, and pending `outbox_events`.
    #[serde(default = "default_prune_orphan_cas")]
    pub prune_orphan_cas: bool,
}

impl Default for LocalCoalesceOptions {
    fn default() -> Self {
        Self {
            dry_run: false,
            keep_recent_hours: DEFAULT_KEEP_RECENT_HOURS,
            prune_orphan_cas: true,
        }
    }
}

/// Summary returned by [`coalesce_local_storage`] (matches desktop IPC `LocalCoalesceResult`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalCoalesceReport {
    pub dry_run: bool,
    pub snapshots_removed: u64,
    pub identical_snapshots_removed: u64,
    pub outbox_events_pruned: u64,
    pub orphan_packs_removed: u64,
    pub orphan_chunks_removed: u64,
    pub bytes_reclaimed: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SnapshotStateSig {
    tip_turn_hash: Option<String>,
    context_blob_sha256: Option<String>,
    artifacts: Vec<ArtifactSignature>,
}

#[derive(Debug, Clone)]
struct SnapNode {
    snapshot_hash: String,
    session_id: String,
    head_id: String,
    original_parent: Option<String>,
    snapshot_kind: SnapshotKind,
    checkpoint_name: Option<String>,
    pack_hash: Option<String>,
    created_at: String,
    hlc: String,
    sig: SnapshotStateSig,
    artifact_chunks: Vec<String>,
}

#[derive(Debug, Clone)]
struct OutboxScanRow {
    event_id: String,
    event_type: String,
    pack_hash: Option<String>,
    payload_json: String,
    hlc: String,
    is_pending: bool,
}

/// Coalesces redundant local snapshots, prunes superseded pending outbox events, and optionally
/// reclaims orphaned `.hpack`/`.hchk` CAS files with zero loss of conversation turns or checkpoints.
pub fn coalesce_local_storage(
    db: &V2Database,
    cas: &LocalCasStore,
    opts: &LocalCoalesceOptions,
) -> CoreResult<LocalCoalesceReport> {
    coalesce_local_storage_at(db, cas, opts, Utc::now())
}

/// Deterministic wall-clock variant of [`coalesce_local_storage`] for reproducible tests.
pub fn coalesce_local_storage_at(
    db: &V2Database,
    cas: &LocalCasStore,
    opts: &LocalCoalesceOptions,
    now: DateTime<Utc>,
) -> CoreResult<LocalCoalesceReport> {
    // 1. Read snapshot DAG, head pointers, turn pack references, and outbox rows.
    let (snaps, head_snapshots, turn_pack_hashes, outbox_rows) = db.with_raw_connection(|conn| {
        let mut head_snaps = HashSet::new();
        {
            let mut stmt = conn.prepare(
                "SELECT head_snapshot_hash FROM session_heads WHERE head_snapshot_hash IS NOT NULL",
            )?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            for r in rows {
                head_snaps.insert(r?);
            }
        }

        let mut turn_packs = HashSet::new();
        {
            let mut stmt = conn.prepare(
                "SELECT DISTINCT pack_hash FROM turns WHERE pack_hash IS NOT NULL",
            )?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            for r in rows {
                turn_packs.insert(r?);
            }
        }

        let mut art_by_snap: HashMap<String, Vec<ArtifactEntry>> = HashMap::new();
        {
            let mut stmt = conn.prepare(
                "SELECT snapshot_hash, relative_path, artifact_kind, content_sha256,
                        size_bytes, mime_type, chunk_hashes_json, dlp_status
                 FROM snapshot_artifacts
                 ORDER BY snapshot_hash ASC, relative_path ASC",
            )?;
            let rows = stmt.query_map([], |row| {
                let snap_hash: String = row.get(0)?;
                let relative_path: String = row.get(1)?;
                let kind_str: String = row.get(2)?;
                let sha_str: String = row.get(3)?;
                let size_bytes: i64 = row.get(4)?;
                let mime_type: Option<String> = row.get(5)?;
                let chunks_json: String = row.get(6)?;
                let dlp_str: String = row.get(7)?;
                Ok((
                    snap_hash,
                    relative_path,
                    kind_str,
                    sha_str,
                    size_bytes,
                    mime_type,
                    chunks_json,
                    dlp_str,
                ))
            })?;
            for r in rows {
                let (
                    snap_hash,
                    relative_path,
                    kind_str,
                    sha_str,
                    size_bytes,
                    mime_type,
                    chunks_json,
                    dlp_str,
                ) = r?;
                let chunk_hashes: Vec<ContentHash> = serde_json::from_str(&chunks_json)?;
                let entry = ArtifactEntry {
                    relative_path,
                    artifact_kind: crate::model::ArtifactKind::from_str(&kind_str)?,
                    content_sha256: ContentHash::parse(&sha_str)?,
                    size_bytes: size_bytes.max(0) as u64,
                    mime_type,
                    chunk_hashes,
                    dlp_status: crate::model::DlpStatus::from_str(&dlp_str)?,
                };
                art_by_snap.entry(snap_hash).or_default().push(entry);
            }
        }

        let mut snap_nodes = Vec::new();
        {
            let mut stmt = conn.prepare(
                "SELECT snapshot_hash, session_id, head_id, parent_snapshot_hash, tip_turn_hash,
                        snapshot_kind, checkpoint_name, context_blob_sha256, pack_hash,
                        created_at, hlc
                 FROM snapshots
                 ORDER BY hlc ASC, created_at ASC, snapshot_hash ASC",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, Option<String>>(6)?,
                    row.get::<_, Option<String>>(7)?,
                    row.get::<_, Option<String>>(8)?,
                    row.get::<_, String>(9)?,
                    row.get::<_, String>(10)?,
                ))
            })?;
            for r in rows {
                let (
                    snapshot_hash,
                    session_id,
                    head_id,
                    original_parent,
                    tip_turn_hash,
                    kind_str,
                    checkpoint_name,
                    context_blob_sha256,
                    pack_hash,
                    created_at,
                    hlc,
                ) = r?;
                let artifacts = art_by_snap.remove(&snapshot_hash).unwrap_or_default();
                let artifact_chunks: Vec<String> = artifacts
                    .iter()
                    .flat_map(|a| a.chunk_hashes.iter().map(|c| c.as_str().to_string()))
                    .collect();
                let sig = SnapshotStateSig {
                    tip_turn_hash,
                    context_blob_sha256,
                    artifacts: canonical_artifact_signatures(&artifacts),
                };
                snap_nodes.push(SnapNode {
                    snapshot_hash,
                    session_id,
                    head_id,
                    original_parent,
                    snapshot_kind: SnapshotKind::from_str(&kind_str)?,
                    checkpoint_name,
                    pack_hash,
                    created_at,
                    hlc,
                    sig,
                    artifact_chunks,
                });
            }
        }

        let mut outbox = Vec::new();
        {
            let mut stmt = conn.prepare(
                "SELECT event_id, event_type, pack_hash, payload_json, uploaded_mask, hlc
                 FROM outbox_events
                 ORDER BY hlc ASC, event_id ASC",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                ))
            })?;
            for r in rows {
                let (event_id, event_type, pack_hash, payload_json, mask_json, hlc) = r?;
                let mask: BTreeMap<String, String> =
                    serde_json::from_str(&mask_json).unwrap_or_default();
                outbox.push(OutboxScanRow {
                    event_id,
                    event_type,
                    pack_hash,
                    payload_json,
                    hlc,
                    is_pending: mask.is_empty(),
                });
            }
        }

        Ok((snap_nodes, head_snaps, turn_packs, outbox))
    })?;

    // 2. Build snapshot DAG maps and strict protected set.
    let node_by_hash: HashMap<String, &SnapNode> = snaps
        .iter()
        .map(|s| (s.snapshot_hash.clone(), s))
        .collect();

    let mut live_parent: HashMap<String, Option<String>> = HashMap::with_capacity(snaps.len());
    let mut live_children: HashMap<String, Vec<String>> = HashMap::new();
    let mut protected: HashSet<String> = head_snapshots;

    for s in &snaps {
        live_parent.insert(s.snapshot_hash.clone(), s.original_parent.clone());
        if matches!(
            s.snapshot_kind,
            SnapshotKind::Checkpoint | SnapshotKind::Fork | SnapshotKind::Synthesize
        ) || s.checkpoint_name.is_some()
        {
            protected.insert(s.snapshot_hash.clone());
        }
        if let Some(ref parent_hash) = s.original_parent {
            live_children
                .entry(parent_hash.clone())
                .or_default()
                .push(s.snapshot_hash.clone());
            // Protect cross-head fork/synthesize origin snapshots.
            if let Some(parent_node) = node_by_hash.get(parent_hash) {
                if parent_node.session_id != s.session_id || parent_node.head_id != s.head_id {
                    protected.insert(parent_hash.clone());
                }
            }
        }
    }

    // Protect any snapshot DAG branch node with >= 2 children.
    for (parent_hash, kids) in &live_children {
        if kids.len() >= 2 {
            protected.insert(parent_hash.clone());
        }
    }

    // Group snapshots per (session_id, head_id) in chronological order.
    let mut by_head: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    for s in &snaps {
        by_head
            .entry((s.session_id.clone(), s.head_id.clone()))
            .or_default()
            .push(s.snapshot_hash.clone());
    }
    for hashes in by_head.values_mut() {
        hashes.sort_by(|a, b| {
            let na = node_by_hash[a];
            let nb = node_by_hash[b];
            na.hlc
                .cmp(&nb.hlc)
                .then_with(|| na.created_at.cmp(&nb.created_at))
                .then_with(|| na.snapshot_hash.cmp(&nb.snapshot_hash))
        });
    }

    let mut removed: HashSet<String> = HashSet::new();
    let mut removed_identical: HashSet<String> = HashSet::new();

    let can_remove = |hash: &str,
                      removed_set: &HashSet<String>,
                      children_map: &HashMap<String, Vec<String>>|
     -> bool {
        !removed_set.contains(hash)
            && !protected.contains(hash)
            && node_by_hash.get(hash).is_some_and(|node| {
                matches!(
                    node.snapshot_kind,
                    SnapshotKind::Auto | SnapshotKind::HeadLatest
                )
            })
            && children_map.get(hash).map_or(0, Vec::len) <= 1
    };

    let fold_out = |hash: &str,
                    is_identical: bool,
                    removed_set: &mut HashSet<String>,
                    identical_set: &mut HashSet<String>,
                    parent_map: &mut HashMap<String, Option<String>>,
                    children_map: &mut HashMap<String, Vec<String>>| {
        removed_set.insert(hash.to_string());
        if is_identical {
            identical_set.insert(hash.to_string());
        }
        let old_parent = parent_map.get(hash).cloned().flatten();
        let kids = children_map.remove(hash).unwrap_or_default();
        if let Some(ref p) = old_parent {
            if let Some(p_kids) = children_map.get_mut(p) {
                p_kids.retain(|k| k != hash);
            }
        }
        for kid in kids {
            parent_map.insert(kid.clone(), old_parent.clone());
            if let Some(ref p) = old_parent {
                children_map.entry(p.clone()).or_default().push(kid);
            }
        }
    };

    // Pass 1a: Fold identical-state duplicate snapshots whose surviving child on the same head
    // has the exact same state signature (regardless of age; walks newest->oldest to retain
    // the newest surviving copy).
    for hashes in by_head.values() {
        for hash in hashes.iter().rev() {
            if !can_remove(hash, &removed, &live_children) {
                continue;
            }
            let node = node_by_hash[hash];
            let same_as_child = live_children
                .get(hash)
                .and_then(|kids| kids.first())
                .and_then(|kid_hash| node_by_hash.get(kid_hash))
                .is_some_and(|kid| {
                    kid.session_id == node.session_id
                        && kid.head_id == node.head_id
                        && kid.sig == node.sig
                });
            if same_as_child {
                fold_out(
                    hash,
                    true,
                    &mut removed,
                    &mut removed_identical,
                    &mut live_parent,
                    &mut live_children,
                );
            }
        }
    }

    // Pass 1b: Fold identical-state duplicate snapshots whose surviving parent on the same head
    // has the exact same state signature (e.g. Auto duplicate immediately following a Checkpoint).
    for hashes in by_head.values() {
        for hash in hashes {
            if !can_remove(hash, &removed, &live_children) {
                continue;
            }
            let node = node_by_hash[hash];
            let same_as_parent = live_parent
                .get(hash)
                .and_then(|p| p.as_ref())
                .and_then(|p_hash| node_by_hash.get(p_hash))
                .is_some_and(|parent| {
                    parent.session_id == node.session_id
                        && parent.head_id == node.head_id
                        && parent.sig == node.sig
                });
            if same_as_parent {
                fold_out(
                    hash,
                    true,
                    &mut removed,
                    &mut removed_identical,
                    &mut live_parent,
                    &mut live_children,
                );
            }
        }
    }

    // Pass 2: Fold intermediate linear-chain Auto / superseded HeadLatest snapshots older than
    // `keep_recent_hours`, re-parenting surviving descendants cleanly.
    let cutoff = now - Duration::hours(opts.keep_recent_hours.min(i64::MAX as u64) as i64);
    for hashes in by_head.values() {
        for hash in hashes {
            if !can_remove(hash, &removed, &live_children) {
                continue;
            }
            let node = node_by_hash[hash];
            let is_older = opts.keep_recent_hours == 0
                || DateTime::parse_from_rfc3339(node.created_at.trim())
                    .map(|dt| dt.with_timezone(&Utc) < cutoff)
                    .unwrap_or(false);
            if is_older {
                fold_out(
                    hash,
                    false,
                    &mut removed,
                    &mut removed_identical,
                    &mut live_parent,
                    &mut live_children,
                );
            }
        }
    }

    // 3. Identify superseded, dangling, or duplicate pending HeadAdvance outbox events safe to prune.
    //    NEVER prune a pack referenced by any `turns` row (100% turn preservation), except when
    //    deduplicating multiple identical `(snapshot_hash, pack_hash)` pending rows where the newest
    //    row is preserved.
    let surviving_snap_packs: HashMap<&str, Option<&str>> = snaps
        .iter()
        .filter(|s| !removed.contains(&s.snapshot_hash))
        .map(|s| (s.snapshot_hash.as_str(), s.pack_hash.as_deref()))
        .collect();

    let mut pruned_outbox_ids: HashSet<String> = HashSet::new();
    // Tracks the newest kept pending `head_advance` event per `(snapshot_hash, pack_hash)`.
    // `outbox_rows` is already ordered by `(hlc ASC, event_id ASC)`, so later entries are newer.
    let mut latest_by_snap_pack: HashMap<(String, String), (&str, &str)> = HashMap::new();
    for row in &outbox_rows {
        if !row.is_pending || row.event_type != "head_advance" {
            continue;
        }
        if let Ok(HwalEventPayload::HeadAdvance {
            snapshot_hash,
            pack_hash,
            ..
        }) = serde_json::from_str::<HwalEventPayload>(&row.payload_json)
        {
            let has_turns = turn_pack_hashes.contains(pack_hash.as_str());
            let snap_removed = removed.contains(snapshot_hash.as_str());
            let snap_missing = !surviving_snap_packs.contains_key(snapshot_hash.as_str());
            let pack_superseded = surviving_snap_packs
                .get(snapshot_hash.as_str())
                .and_then(|p| *p)
                != Some(pack_hash.as_str());

            if !has_turns && (snap_removed || snap_missing || pack_superseded) {
                pruned_outbox_ids.insert(row.event_id.clone());
                continue;
            }

            let key = (snapshot_hash.to_string(), pack_hash.to_string());
            if let Some((prev_hlc, prev_event_id)) = latest_by_snap_pack.get(&key).copied() {
                if (row.hlc.as_str(), row.event_id.as_str()) >= (prev_hlc, prev_event_id) {
                    pruned_outbox_ids.insert(prev_event_id.to_string());
                    latest_by_snap_pack.insert(key, (row.hlc.as_str(), row.event_id.as_str()));
                } else {
                    pruned_outbox_ids.insert(row.event_id.clone());
                }
            } else {
                latest_by_snap_pack.insert(key, (row.hlc.as_str(), row.event_id.as_str()));
            }
        }
    }

    // 4. Commit snapshot re-parenting, snapshot deletions, and outbox pruning atomically.
    if !opts.dry_run && (!removed.is_empty() || !pruned_outbox_ids.is_empty()) {
        db.with_immediate_tx(|tx| {
            let conn = tx.raw_conn();
            let mut reparent_stmt = conn.prepare_cached(
                "UPDATE snapshots SET parent_snapshot_hash = ?2 WHERE snapshot_hash = ?1",
            )?;
            for s in &snaps {
                if removed.contains(&s.snapshot_hash) {
                    continue;
                }
                let next_parent = live_parent.get(&s.snapshot_hash).cloned().flatten();
                if next_parent != s.original_parent {
                    reparent_stmt.execute(params![s.snapshot_hash, next_parent])?;
                }
            }

            let mut del_snap_stmt =
                conn.prepare_cached("DELETE FROM snapshots WHERE snapshot_hash = ?1")?;
            for snap_hash in &removed {
                del_snap_stmt.execute(params![snap_hash])?;
            }

            let mut del_outbox_stmt =
                conn.prepare_cached("DELETE FROM outbox_events WHERE event_id = ?1")?;
            for ev_id in &pruned_outbox_ids {
                del_outbox_stmt.execute(params![ev_id])?;
            }

            Ok(())
        })?;
    }

    // 5. Scan (and when !dry_run, reclaim) orphaned .hpack / .hchk files in local CAS.
    let mut orphan_packs_removed = 0u64;
    let mut orphan_chunks_removed = 0u64;
    let mut bytes_reclaimed = 0u64;

    if opts.prune_orphan_cas {
        let mut referenced_packs: HashSet<String> = turn_pack_hashes;
        let mut referenced_chunks: HashSet<String> = HashSet::new();

        for s in &snaps {
            if removed.contains(&s.snapshot_hash) {
                continue;
            }
            if let Some(ref ph) = s.pack_hash {
                referenced_packs.insert(ph.clone());
            }
            for ch in &s.artifact_chunks {
                referenced_chunks.insert(ch.clone());
            }
        }

        for row in &outbox_rows {
            if !row.is_pending || pruned_outbox_ids.contains(&row.event_id) {
                continue;
            }
            if let Some(ref ph) = row.pack_hash {
                referenced_packs.insert(ph.clone());
            }
            if row.event_type == "head_advance" {
                if let Ok(HwalEventPayload::HeadAdvance {
                    pack_hash,
                    required_chunks,
                    turn_blob_chunks,
                    ..
                }) = serde_json::from_str::<HwalEventPayload>(&row.payload_json)
                {
                    referenced_packs.insert(pack_hash.as_str().to_string());
                    for ch in required_chunks.iter().chain(turn_blob_chunks.iter()) {
                        referenced_chunks.insert(ch.as_str().to_string());
                    }
                }
            }
        }

        // Also protect any TurnBlob chunks referenced via `<<HUMA_BLOB:...>>` inside surviving packs.
        for pack_hash in &referenced_packs {
            if let Ok(Some(entries)) = cas.read_pack(pack_hash) {
                for entry in entries {
                    if entry.kind == PackEntryKind::TurnObject {
                        if let Ok(turn) = serde_json::from_slice::<TurnObject>(&entry.payload) {
                            for ch in extract_turn_blob_hashes(&turn.content) {
                                referenced_chunks.insert(ch.as_str().to_string());
                            }
                        }
                    }
                }
            }
        }

        // Scan packs directory
        let packs_root = cas.root_dir().join("objects").join("packs");
        for (hash, path, file_len) in scan_cas_files(&packs_root, "hpack")? {
            if !referenced_packs.contains(&hash) {
                orphan_packs_removed += 1;
                bytes_reclaimed = bytes_reclaimed.saturating_add(file_len);
                if !opts.dry_run {
                    let _ = fs::remove_file(&path);
                }
            }
        }

        // Scan chunks directory
        let chunks_root = cas.root_dir().join("objects").join("chunks");
        let mut deleted_chunk_hashes: Vec<String> = Vec::new();
        for (hash, path, file_len) in scan_cas_files(&chunks_root, "hchk")? {
            if !referenced_chunks.contains(&hash) {
                orphan_chunks_removed += 1;
                bytes_reclaimed = bytes_reclaimed.saturating_add(file_len);
                if !opts.dry_run && fs::remove_file(&path).is_ok() {
                    deleted_chunk_hashes.push(hash);
                }
            }
        }

        if !opts.dry_run && !deleted_chunk_hashes.is_empty() {
            db.with_immediate_tx(|tx| {
                let mut stmt = tx
                    .raw_conn()
                    .prepare_cached("DELETE FROM local_chunks WHERE chunk_hash = ?1")?;
                for ch in &deleted_chunk_hashes {
                    stmt.execute(params![ch])?;
                }
                Ok(())
            })?;
        }
    }

    Ok(LocalCoalesceReport {
        dry_run: opts.dry_run,
        snapshots_removed: removed.len() as u64,
        identical_snapshots_removed: removed_identical.len() as u64,
        outbox_events_pruned: pruned_outbox_ids.len() as u64,
        orphan_packs_removed,
        orphan_chunks_removed,
        bytes_reclaimed,
    })
}

/// Scans `<cas_dir>/<prefix2>/<64hex>.<ext>` ignoring temporary files or unexpected entries.
fn scan_cas_files(
    base_dir: &Path,
    expected_ext: &str,
) -> CoreResult<Vec<(String, std::path::PathBuf, u64)>> {
    let mut found = Vec::new();
    let Ok(buckets) = fs::read_dir(base_dir) else {
        return Ok(found);
    };

    for bucket_entry in buckets.flatten() {
        let bucket_path = bucket_entry.path();
        if !bucket_path.is_dir() {
            continue;
        }
        let Ok(files) = fs::read_dir(&bucket_path) else {
            continue;
        };
        for file_entry in files.flatten() {
            let path = file_entry.path();
            let Ok(meta) = file_entry.metadata() else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some(expected_ext) {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if ContentHash::parse(stem).is_err() {
                continue;
            }
            found.push((stem.to_string(), path, meta.len()));
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cas::pack_entry_for_snapshot;
    use crate::dlp::DefaultDlpScanner;
    use crate::hash::{hash_snapshot, SnapshotHashInput};
    use crate::hlc::HlcClock;
    use crate::ids::{HarnessId, ProjectId};
    use crate::ingest::{
        create_explicit_fork, ingest_exported_session, ExplicitForkRequest, IngestArtifact,
        IngestRequest, IngestTurn,
    };
    use crate::model::{
        ArtifactKind, ForkReason, HwalEvent, ProjectKind, SnapshotObject, TurnRole, TurnStatus,
        TurnType,
    };
    use crate::traits::DlpPolicy;
    use crate::wal::hwal_event_to_outbox_record;
    use uuid::Uuid;

    fn test_project() -> crate::fingerprint::ProjectIdentity {
        crate::fingerprint::ProjectIdentity {
            project_id: ProjectId::new("git-1122334455667788").unwrap(),
            name: "huma-plan-c".to_string(),
            kind: ProjectKind::Git,
            root_path: None,
            git_root_commit: Some("1111111111111111111111111111111111111111".to_string()),
            git_remote_url: Some("github.com/huma/huma".to_string()),
            raw_git_remote_url: None,
            code_commit_sha: None,
            code_branch: None,
        }
    }

    fn make_turn(step: u64, text: &str, created_at: &str) -> IngestTurn {
        IngestTurn {
            step_index: Some(step),
            role: if step % 2 == 0 {
                TurnRole::User
            } else {
                TurnRole::Assistant
            },
            turn_type: TurnType::Message,
            content: text.to_string(),
            thinking: None,
            tool_calls: Vec::new(),
            model: Some("claude-sonnet".to_string()),
            status: TurnStatus::Completed,
            usage: None,
            code_provenance: None,
            created_at: created_at.to_string(),
            metadata: None,
        }
    }

    #[test]
    fn folds_identical_auto_duplicates_linear_old_chain_preserves_checkpoints_forks_and_turns_and_reclaims_orphans() {
        let tmp = tempfile::tempdir().unwrap();
        let db = V2Database::open(tmp.path().join("index.db")).unwrap();
        let cas = LocalCasStore::open(tmp.path().join("cas")).unwrap();
        let clock = HlcClock::for_device("mac-coalesce");
        let dlp = DefaultDlpScanner::new();
        let policy = DlpPolicy::enterprise_default();
        let proj = test_project();

        let now = DateTime::parse_from_rfc3339("2026-12-04T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let t_72h_ago = "2026-12-01T12:00:00Z";
        let t_60h_ago = "2026-12-02T00:00:00Z";
        let t_48h_ago = "2026-12-02T12:00:00Z";
        let t_36h_ago = "2026-12-03T00:00:00Z";
        let t_2h_ago = "2026-12-04T10:00:00Z";
        let t_1h_ago = "2026-12-04T11:00:00Z";

        // 1. Initial HeadLatest 72h ago (with turn 0 + old artifact v1)
        let out0 = ingest_exported_session(
            &IngestRequest {
                device_id: "mac-coalesce".to_string(),
                harness: HarnessId::ClaudeCode,
                conversation_id: Some("conv-coalesce".to_string()),
                title: "Coalesce Stress".to_string(),
                project_identity_override: Some(proj.clone()),
                created_at: t_72h_ago.to_string(),
                updated_at: t_72h_ago.to_string(),
                turns: vec![make_turn(0, "Turn zero with real code", t_72h_ago)],
                artifacts: vec![IngestArtifact {
                    relative_path: "plan.md".to_string(),
                    artifact_kind: ArtifactKind::User,
                    bytes: b"plan v1 old bytes".to_vec(),
                    mime_type: Some("text/markdown".to_string()),
                }],
                snapshot_kind: SnapshotKind::HeadLatest,
                ..Default::default()
            },
            &db,
            &cas,
            &clock,
            &dlp,
            &policy,
        )
        .unwrap();

        // 2. Old Auto 60h ago (turn 1 + artifact v2 — superseded later -> orphan chunk for v1!)
        let out1 = ingest_exported_session(
            &IngestRequest {
                device_id: "mac-coalesce".to_string(),
                harness: HarnessId::ClaudeCode,
                conversation_id: Some("conv-coalesce".to_string()),
                title: "Coalesce Stress".to_string(),
                project_identity_override: Some(proj.clone()),
                created_at: t_72h_ago.to_string(),
                updated_at: t_60h_ago.to_string(),
                turns: vec![
                    make_turn(0, "Turn zero with real code", t_72h_ago),
                    make_turn(1, "Turn one intermediate", t_60h_ago),
                ],
                artifacts: vec![IngestArtifact {
                    relative_path: "plan.md".to_string(),
                    artifact_kind: ArtifactKind::User,
                    bytes: b"plan v2 intermediate".to_vec(),
                    mime_type: Some("text/markdown".to_string()),
                }],
                snapshot_kind: SnapshotKind::Auto,
                ..Default::default()
            },
            &db,
            &cas,
            &clock,
            &dlp,
            &policy,
        )
        .unwrap();

        // 3. Explicit Checkpoint 48h ago (MUST BE KEPT!)
        let out_cp = ingest_exported_session(
            &IngestRequest {
                device_id: "mac-coalesce".to_string(),
                harness: HarnessId::ClaudeCode,
                conversation_id: Some("conv-coalesce".to_string()),
                title: "Coalesce Stress".to_string(),
                project_identity_override: Some(proj.clone()),
                created_at: t_72h_ago.to_string(),
                updated_at: t_48h_ago.to_string(),
                turns: vec![
                    make_turn(0, "Turn zero with real code", t_72h_ago),
                    make_turn(1, "Turn one intermediate", t_60h_ago),
                ],
                artifacts: vec![IngestArtifact {
                    relative_path: "plan.md".to_string(),
                    artifact_kind: ArtifactKind::User,
                    bytes: b"plan v2 checkpoint".to_vec(),
                    mime_type: Some("text/markdown".to_string()),
                }],
                snapshot_kind: SnapshotKind::Checkpoint,
                checkpoint_name: Some("milestone-1".to_string()),
                ..Default::default()
            },
            &db,
            &cas,
            &clock,
            &dlp,
            &policy,
        )
        .unwrap();

        // 4. Create an explicit Fork off this head (MUST BE KEPT!)
        let fork = create_explicit_fork(
            &ExplicitForkRequest {
                session_id: out0.session_id,
                source_head_id: out0.head_id.clone(),
                target_device_id: "mac-coalesce".to_string(),
                target_owner_actor_id: None,
                target_harness: HarnessId::Codex,
                branch_name: Some("codex-branch".to_string()),
                fork_reason: ForkReason::CrossHarnessHandoff,
                target_conversation_id: Some("conv-codex".to_string()),
                bind_locally: true,
                created_at: Some(t_36h_ago.to_string()),
            },
            &db,
            &cas,
            &clock,
        )
        .unwrap();

        // 5. Simulate legacy v2.0.x bug: manually insert 5 identical-state 0-turn Auto snapshots
        //    + their 0-turn .hpack files + pending HeadAdvance outbox events (recent, 2h ago!).
        let mut parent_cursor = out_cp.snapshot_hash.clone();
        let cp_snap = db.get_snapshot(&out_cp.snapshot_hash).unwrap().unwrap();
        let mut phantom_packs = Vec::new();
        for dup_idx in 0..5 {
            let dup_ts = format!("2026-12-04T10:0{dup_idx}:00Z");
            let dup_hlc = clock.tick();
            let dup_hash = hash_snapshot(&SnapshotHashInput {
                session_id: out0.session_id,
                head_id: out0.head_id.clone(),
                parent_snapshot_hash: Some(parent_cursor.clone()),
                tip_turn_hash: cp_snap.tip_turn_hash.clone(),
                snapshot_kind: SnapshotKind::Auto,
                checkpoint_name: None,
                context_blob_sha256: cp_snap.context_blob_sha256.clone(),
                artifacts: cp_snap.artifacts.clone(),
                created_at: dup_ts.clone(),
            })
            .unwrap();
            let mut dup_snap = SnapshotObject {
                snapshot_hash: dup_hash.clone(),
                session_id: out0.session_id,
                head_id: out0.head_id.clone(),
                parent_snapshot_hash: Some(parent_cursor.clone()),
                tip_turn_hash: cp_snap.tip_turn_hash.clone(),
                snapshot_kind: SnapshotKind::Auto,
                checkpoint_name: None,
                context_blob_sha256: cp_snap.context_blob_sha256.clone(),
                artifacts: cp_snap.artifacts.clone(),
                pack_hash: None,
                created_at: dup_ts.clone(),
                hlc: dup_hlc,
            };
            let pack_rec = cas
                .write_pack(&[pack_entry_for_snapshot(&dup_snap).unwrap()])
                .unwrap();
            dup_snap.pack_hash = Some(pack_rec.pack_hash.clone());
            phantom_packs.push(pack_rec.pack_hash.clone());

            db.insert_snapshot(&dup_snap).unwrap();
            let head_ev = HwalEvent {
                event_id: Uuid::now_v7(),
                hlc: dup_hlc,
                payload: HwalEventPayload::HeadAdvance {
                    project_id: out0.project_id.clone(),
                    session_id: out0.session_id,
                    head_id: out0.head_id.clone(),
                    harness: HarnessId::ClaudeCode,
                    source_conversation_id: Some("conv-coalesce".to_string()),
                    snapshot_hash: dup_hash.clone(),
                    tip_turn_hash: cp_snap.tip_turn_hash.clone(),
                    pack_hash: pack_rec.pack_hash,
                    required_chunks: Vec::new(),
                    turn_blob_chunks: Vec::new(),
                    forked_from: None,
                },
            };
            db.enqueue_outbox_event(&hwal_event_to_outbox_record(&head_ev, &dup_ts).unwrap())
                .unwrap();
            let mut head = db.get_head(out0.session_id, &out0.head_id).unwrap().unwrap();
            head.head_snapshot_hash = Some(dup_hash.clone());
            head.updated_hlc = dup_hlc;
            db.upsert_head(&head).unwrap();
            parent_cursor = dup_hash;
        }

        // 6. Recent real turn 1h ago (with final artifact v3 -> current HEAD)
        let out_head = ingest_exported_session(
            &IngestRequest {
                device_id: "mac-coalesce".to_string(),
                harness: HarnessId::ClaudeCode,
                conversation_id: Some("conv-coalesce".to_string()),
                title: "Coalesce Stress".to_string(),
                project_identity_override: Some(proj),
                created_at: t_72h_ago.to_string(),
                updated_at: t_1h_ago.to_string(),
                turns: vec![
                    make_turn(0, "Turn zero with real code", t_72h_ago),
                    make_turn(1, "Turn one intermediate", t_60h_ago),
                    make_turn(2, "Turn two latest recent", t_1h_ago),
                ],
                artifacts: vec![IngestArtifact {
                    relative_path: "plan.md".to_string(),
                    artifact_kind: ArtifactKind::User,
                    bytes: b"plan v3 final".to_vec(),
                    mime_type: Some("text/markdown".to_string()),
                }],
                snapshot_kind: SnapshotKind::HeadLatest,
                ..Default::default()
            },
            &db,
            &cas,
            &clock,
            &dlp,
            &policy,
        )
        .unwrap();

        // Also drop an unreferenced stray orphan chunk in CAS to verify chunk reclamation
        let orphan_chunk = cas.put_chunk_raw(b"totally orphaned chunk payload").unwrap();
        assert!(cas.has_chunk(orphan_chunk.chunk_hash.as_str()));

        // Mark all real pre-existing turns' outbox events uploaded? Leave them pending to prove
        // outbox events carrying turns (out0, out1) are NEVER pruned while 0-turn phantoms ARE!
        let snaps_before = db
            .list_snapshots_for_head(out0.session_id, &out0.head_id, 100)
            .unwrap()
            .len();
        assert_eq!(snaps_before, 9); // out0 + out1 + cp + 5 identical dups + out_head

        // Dry run MUST NOT mutate DB or disk while reporting exact preview counts!
        let dry = coalesce_local_storage_at(
            &db,
            &cas,
            &LocalCoalesceOptions {
                dry_run: true,
                keep_recent_hours: 24,
                prune_orphan_cas: true,
            },
            now,
        )
        .unwrap();
        assert!(dry.dry_run);
        assert_eq!(dry.identical_snapshots_removed, 5);
        assert_eq!(dry.snapshots_removed, 7); // 5 identical + out0 + out1
        assert_eq!(dry.outbox_events_pruned, 5); // all 5 0-turn phantom HeadAdvance events!
        assert_eq!(dry.orphan_packs_removed, 5); // all 5 phantom packs (out0/out1 packs kept for turns!)
        assert!(dry.orphan_chunks_removed >= 1); // stray orphan chunk
        assert!(dry.bytes_reclaimed > 0);
        assert_eq!(
            db.list_snapshots_for_head(out0.session_id, &out0.head_id, 100)
                .unwrap()
                .len(),
            9
        );
        assert!(cas.has_chunk(orphan_chunk.chunk_hash.as_str()));
        for ph in &phantom_packs {
            assert!(cas.has_pack(ph.as_str()));
        }

        // Live run executes cleanly and matches dry-run numbers!
        let live = coalesce_local_storage_at(
            &db,
            &cas,
            &LocalCoalesceOptions {
                dry_run: false,
                keep_recent_hours: 24,
                prune_orphan_cas: true,
            },
            now,
        )
        .unwrap();
        assert!(!live.dry_run);
        assert_eq!(live.snapshots_removed, dry.snapshots_removed);
        assert_eq!(live.identical_snapshots_removed, dry.identical_snapshots_removed);
        assert_eq!(live.outbox_events_pruned, dry.outbox_events_pruned);
        assert_eq!(live.orphan_packs_removed, dry.orphan_packs_removed);
        assert_eq!(live.orphan_chunks_removed, dry.orphan_chunks_removed);
        assert_eq!(live.bytes_reclaimed, dry.bytes_reclaimed);

        // Surviving main head snapshots: ONLY checkpoint + current HEAD, cleanly re-parented!
        let surviving = db
            .list_snapshots_for_head(out0.session_id, &out0.head_id, 100)
            .unwrap();
        assert_eq!(surviving.len(), 2);
        let head_snap = db.get_snapshot(&out_head.snapshot_hash).unwrap().unwrap();
        assert_eq!(head_snap.parent_snapshot_hash, Some(out_cp.snapshot_hash.clone()));
        let kept_cp = db.get_snapshot(&out_cp.snapshot_hash).unwrap().unwrap();
        assert_eq!(kept_cp.parent_snapshot_hash, None);

        // Fork snapshot intact!
        assert!(db.get_snapshot(&fork.snapshot.snapshot_hash).unwrap().unwrap().snapshot_kind == SnapshotKind::Fork);

        // 100% of conversation turns + their backing .hpack files intact!
        let all_turns = db.list_turns_for_session(out0.session_id).unwrap();
        assert_eq!(all_turns.len(), 3);
        assert!(cas.has_pack(out0.pack_hash.as_str()));
        assert!(cas.has_pack(out1.pack_hash.as_str()));
        assert!(cas.has_pack(out_head.pack_hash.as_str()));

        // Phantom packs & orphan chunk reclaimed from disk!
        for ph in &phantom_packs {
            assert!(!cas.has_pack(ph.as_str()));
        }
        assert!(!cas.has_chunk(orphan_chunk.chunk_hash.as_str()));

        // Re-running coalesce is now a complete 0-op!
        let second = coalesce_local_storage_at(
            &db,
            &cas,
            &LocalCoalesceOptions::default(),
            now,
        )
        .unwrap();
        assert_eq!(second.snapshots_removed, 0);
        assert_eq!(second.outbox_events_pruned, 0);
        assert_eq!(second.orphan_packs_removed, 0);
        assert_eq!(second.orphan_chunks_removed, 0);
        let _ = t_2h_ago;
    }

    #[test]
    fn prunes_dangling_snapshot_superseded_pack_hash_and_duplicate_outbox_rows_and_reclaims_dead_packs() {
        let tmp = tempfile::tempdir().unwrap();
        let db = V2Database::open(tmp.path().join("index.db")).unwrap();
        let cas = LocalCasStore::open(tmp.path().join("cas")).unwrap();
        let clock = HlcClock::for_device("mac-dead-packs");
        let dlp = DefaultDlpScanner::new();
        let policy = DlpPolicy::enterprise_default();
        let proj = test_project();

        let now = DateTime::parse_from_rfc3339("2026-12-04T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let ts_live = "2026-12-04T11:30:00Z";

        // 1. Ingest a real live session with 2 turns so `snapshots` has 1 live snapshot & pack
        let live = ingest_exported_session(
            &IngestRequest {
                device_id: "mac-dead-packs".to_string(),
                harness: HarnessId::ClaudeCode,
                conversation_id: Some("conv-dead-packs".to_string()),
                title: "Dead Pack Pruning".to_string(),
                project_identity_override: Some(proj),
                created_at: ts_live.to_string(),
                updated_at: ts_live.to_string(),
                turns: vec![
                    make_turn(0, "Live user turn must survive", ts_live),
                    make_turn(1, "Live assistant turn must survive", ts_live),
                ],
                snapshot_kind: SnapshotKind::HeadLatest,
                ..Default::default()
            },
            &db,
            &cas,
            &clock,
            &dlp,
            &policy,
        )
        .unwrap();

        let live_snap = db.get_snapshot(&live.snapshot_hash).unwrap().unwrap();
        let live_pack_hash = live.pack_hash.clone();
        assert_eq!(live_snap.pack_hash.as_ref(), Some(&live_pack_hash));

        // 2. Create a dead pack for a DANGLING snapshot_hash (absent from `snapshots` table!)
        //    with 0 turns referencing it.
        let dangling_snap_hash = ContentHash::from_bytes([0xAB; 32]);
        let dangling_snap = SnapshotObject {
            snapshot_hash: dangling_snap_hash.clone(),
            session_id: live.session_id,
            head_id: live.head_id.clone(),
            parent_snapshot_hash: None,
            tip_turn_hash: None,
            snapshot_kind: SnapshotKind::Auto,
            checkpoint_name: None,
            context_blob_sha256: None,
            artifacts: Vec::new(),
            pack_hash: None,
            created_at: "2026-12-04T11:00:00Z".to_string(),
            hlc: clock.tick(),
        };
        let dangling_pack = cas
            .write_pack(&[pack_entry_for_snapshot(&dangling_snap).unwrap()])
            .unwrap();
        let dangling_pack_bytes = fs::metadata(cas.pack_path(dangling_pack.pack_hash.as_str()).unwrap())
            .unwrap()
            .len();
        let dangling_ev = HwalEvent {
            event_id: Uuid::now_v7(),
            hlc: clock.tick(),
            payload: HwalEventPayload::HeadAdvance {
                project_id: live.project_id.clone(),
                session_id: live.session_id,
                head_id: live.head_id.clone(),
                harness: HarnessId::ClaudeCode,
                source_conversation_id: Some("conv-dead-packs".to_string()),
                snapshot_hash: dangling_snap_hash,
                tip_turn_hash: None,
                pack_hash: dangling_pack.pack_hash.clone(),
                required_chunks: Vec::new(),
                turn_blob_chunks: Vec::new(),
                forked_from: None,
            },
        };
        db.enqueue_outbox_event(&hwal_event_to_outbox_record(&dangling_ev, "2026-12-04T11:00:00Z").unwrap())
            .unwrap();

        // 3. Create a dead SUPERSEDED pack pointing to the EXISTING live `snapshot_hash`
        //    whose `pack_hash` != `snapshots.pack_hash` and is referenced by 0 `turns`.
        let mut superseded_snap_stub = live_snap.clone();
        superseded_snap_stub.created_at = "2026-12-04T11:05:00Z".to_string();
        let superseded_pack = cas
            .write_pack(&[pack_entry_for_snapshot(&superseded_snap_stub).unwrap()])
            .unwrap();
        assert_ne!(superseded_pack.pack_hash, live_pack_hash);
        let superseded_pack_bytes =
            fs::metadata(cas.pack_path(superseded_pack.pack_hash.as_str()).unwrap())
                .unwrap()
                .len();
        let superseded_ev = HwalEvent {
            event_id: Uuid::now_v7(),
            hlc: clock.tick(),
            payload: HwalEventPayload::HeadAdvance {
                project_id: live.project_id.clone(),
                session_id: live.session_id,
                head_id: live.head_id.clone(),
                harness: HarnessId::ClaudeCode,
                source_conversation_id: Some("conv-dead-packs".to_string()),
                snapshot_hash: live.snapshot_hash.clone(),
                tip_turn_hash: live_snap.tip_turn_hash.clone(),
                pack_hash: superseded_pack.pack_hash.clone(),
                required_chunks: Vec::new(),
                turn_blob_chunks: Vec::new(),
                forked_from: None,
            },
        };
        db.enqueue_outbox_event(
            &hwal_event_to_outbox_record(&superseded_ev, "2026-12-04T11:05:00Z").unwrap(),
        )
        .unwrap();

        // 4. Enqueue a DUPLICATE pending `head_advance` with the EXACT same `(live.snapshot_hash, live_pack_hash)`
        //    at a newer HLC -> older duplicate must be pruned while newest survives!
        let dup_newer_ev = HwalEvent {
            event_id: Uuid::now_v7(),
            hlc: clock.tick(),
            payload: HwalEventPayload::HeadAdvance {
                project_id: live.project_id.clone(),
                session_id: live.session_id,
                head_id: live.head_id.clone(),
                harness: HarnessId::ClaudeCode,
                source_conversation_id: Some("conv-dead-packs".to_string()),
                snapshot_hash: live.snapshot_hash.clone(),
                tip_turn_hash: live_snap.tip_turn_hash.clone(),
                pack_hash: live_pack_hash.clone(),
                required_chunks: Vec::new(),
                turn_blob_chunks: Vec::new(),
                forked_from: None,
            },
        };
        db.enqueue_outbox_event(
            &hwal_event_to_outbox_record(&dup_newer_ev, "2026-12-04T11:35:00Z").unwrap(),
        )
        .unwrap();

        // 5. Enqueue a dangling-snapshot outbox row whose `pack_hash` IS referenced by `turns`
        //    (live_pack_hash) -> MUST NOT be pruned!
        let turn_carrying_dangling_ev = HwalEvent {
            event_id: Uuid::now_v7(),
            hlc: clock.tick(),
            payload: HwalEventPayload::HeadAdvance {
                project_id: live.project_id.clone(),
                session_id: live.session_id,
                head_id: live.head_id.clone(),
                harness: HarnessId::ClaudeCode,
                source_conversation_id: Some("conv-dead-packs".to_string()),
                snapshot_hash: ContentHash::from_bytes([0xCD; 32]),
                tip_turn_hash: live_snap.tip_turn_hash.clone(),
                pack_hash: live_pack_hash.clone(),
                required_chunks: Vec::new(),
                turn_blob_chunks: Vec::new(),
                forked_from: None,
            },
        };
        db.enqueue_outbox_event(
            &hwal_event_to_outbox_record(&turn_carrying_dangling_ev, "2026-12-04T11:36:00Z")
                .unwrap(),
        )
        .unwrap();

        let expected_reclaimed = dangling_pack_bytes + superseded_pack_bytes;

        // Dry run previews exact pruning & byte reclamation without mutating DB or CAS
        let dry = coalesce_local_storage_at(
            &db,
            &cas,
            &LocalCoalesceOptions {
                dry_run: true,
                keep_recent_hours: 24,
                prune_orphan_cas: true,
            },
            now,
        )
        .unwrap();
        assert_eq!(dry.snapshots_removed, 0);
        assert_eq!(
            dry.outbox_events_pruned, 3,
            "must prune dangling + superseded + older exact-duplicate head_advance rows"
        );
        assert_eq!(
            dry.orphan_packs_removed, 2,
            "must reclaim both dangling and superseded dead .hpack files"
        );
        assert_eq!(dry.bytes_reclaimed, expected_reclaimed);
        assert!(cas.has_pack(dangling_pack.pack_hash.as_str()));
        assert!(cas.has_pack(superseded_pack.pack_hash.as_str()));

        // Live run executes identically
        let live_rep = coalesce_local_storage_at(
            &db,
            &cas,
            &LocalCoalesceOptions {
                dry_run: false,
                keep_recent_hours: 24,
                prune_orphan_cas: true,
            },
            now,
        )
        .unwrap();
        assert_eq!(live_rep.outbox_events_pruned, 3);
        assert_eq!(live_rep.orphan_packs_removed, 2);
        assert_eq!(live_rep.bytes_reclaimed, expected_reclaimed);

        // Both dead packs are gone from disk; live pack & 100% of turns remain intact!
        assert!(!cas.has_pack(dangling_pack.pack_hash.as_str()));
        assert!(!cas.has_pack(superseded_pack.pack_hash.as_str()));
        assert!(cas.has_pack(live_pack_hash.as_str()));
        assert_eq!(db.list_turns_for_session(live.session_id).unwrap().len(), 2);

        // Verify surviving pending head_advance rows: newest `(live_snap, live_pack)` + turn-carrying row
        let remaining_head_advances: Vec<Uuid> = db
            .list_pending_outbox_events("origin", false, 100)
            .unwrap()
            .into_iter()
            .filter(|ev| ev.event_type == "head_advance")
            .map(|ev| ev.event_id)
            .collect();
        assert_eq!(remaining_head_advances.len(), 2);
        assert!(remaining_head_advances.contains(&dup_newer_ev.event_id));
        assert!(remaining_head_advances.contains(&turn_carrying_dangling_ev.event_id));
        assert!(!remaining_head_advances.contains(&dangling_ev.event_id));
        assert!(!remaining_head_advances.contains(&superseded_ev.event_id));

        // Second run is a clean 0-op
        let second = coalesce_local_storage_at(
            &db,
            &cas,
            &LocalCoalesceOptions::default(),
            now,
        )
        .unwrap();
        assert_eq!(second.outbox_events_pruned, 0);
        assert_eq!(second.orphan_packs_removed, 0);
    }
}
