//! High-level Mode A Sync Engine bridging [`V2Database`], [`LocalCasStore`], [`ModeACatalog`],
//! and [`HlcClock`] (`ARCHITECTURE_V2.md` §5.2, ADR-5, ADR-6).

use crate::mode_a::catalog::{ModeACatalog, PulledEventWithWriter};
use crate::mode_a::layout;
use crate::{PushBatch, StorageError, StorageResult, SyncCatalog, SyncCursorSet};
use chrono::Utc;
use futures_util::stream::{self, StreamExt, TryStreamExt};
use huma_core::cas::{CasStore, LocalCasStore};
use huma_core::db::{LocalChunkRecord, RemoteObjectRecord, SyncCursorRecord, V2Database};
use huma_core::hlc::{HlcClock, HlcDriftWarning};
use huma_core::ids::{ContentHash, HeadId, SessionId};
use huma_core::model::{ArtifactKind, DlpStatus, HwalEventPayload, HwalSegment};
use huma_core::wal::{apply_hwal_segment_with_cas, drain_outbox_to_hwal};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;

/// Controls whether large native binary mirror chunks (`.db` / `.pb`) are downloaded on pull
/// (`ADR-6`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HydrationMode {
    /// Default (`ADR-6`): pulls metadata & text Turn `.hpack`s immediately (enabling instant local
    /// FTS5 search), while skipping large native mirror chunks until preview/restore.
    #[default]
    OnDemand,
    /// Warm backup mode: downloads all referenced chunks immediately during pull.
    Eager,
}

/// Options for [`ModeASyncEngine::push_pending`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushOptions {
    pub writer_device_id: String,
    pub batch_limit: usize,
}

impl PushOptions {
    pub fn new(writer_device_id: impl Into<String>) -> Self {
        Self {
            writer_device_id: writer_device_id.into(),
            batch_limit: 500,
        }
    }

    pub fn with_batch_limit(mut self, batch_limit: usize) -> Self {
        self.batch_limit = batch_limit.max(1);
        self
    }
}

/// Metrics & cursor summary returned by [`ModeASyncEngine::push_pending`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PushReport {
    pub events_pushed: usize,
    pub packs_uploaded: usize,
    pub packs_skipped_cached: usize,
    pub chunks_uploaded: usize,
    pub chunks_skipped_cached: usize,
    pub wire_bytes_uploaded: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wal_cursor: Option<String>,
}

/// Metrics & indexing summary returned by [`ModeASyncEngine::pull_and_apply`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullReport {
    pub events_pulled: usize,
    pub packs_downloaded: usize,
    pub chunks_downloaded: usize,
    pub turns_indexed: usize,
    pub snapshots_indexed: usize,
    pub heads_advanced: usize,
    pub hydration_mode: HydrationMode,
    pub drift_warnings: Vec<HlcDriftWarning>,
}

/// Summary returned by [`ModeASyncEngine::hydrate_head_on_demand`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HydrateHeadReport {
    pub session_id: SessionId,
    pub head_id: HeadId,
    pub chunks_fetched: usize,
    pub chunks_already_local: usize,
    pub bytes_fetched: u64,
    pub native_mirror_hydrated: bool,
}

/// Combined summary returned by [`ModeASyncEngine::sync_bidirectional`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BidirectionalSyncReport {
    pub pull: PullReport,
    pub push: PushReport,
}

/// High-level Mode A synchronization engine coordinating local SQLite (`V2Database`), local
/// FastCDC/HPACK1 CAS (`LocalCasStore`), Hybrid Logical Clock (`HlcClock`), and a remote
/// [`ModeACatalog`].
#[derive(Debug, Clone)]
pub struct ModeASyncEngine {
    catalog: Arc<ModeACatalog>,
}

impl ModeASyncEngine {
    pub fn new(catalog: Arc<ModeACatalog>) -> Self {
        Self { catalog }
    }

    pub fn catalog(&self) -> &Arc<ModeACatalog> {
        &self.catalog
    }

    /// Reads unuploaded `outbox_events`, filters out already-synced packs/chunks using the local
    /// `db.remote_objects` cache (**ZERO remote `exists()` calls!**), uploads only delta packs &
    /// chunks + one immutable writer-owned `.hwal` segment, and records completion atomically.
    pub async fn push_pending(
        &self,
        db: &V2Database,
        cas: &LocalCasStore,
        remote_name: &str,
        opts: &PushOptions,
    ) -> StorageResult<PushReport> {
        let Some(drained) =
            drain_outbox_to_hwal(db, &opts.writer_device_id, remote_name, opts.batch_limit)?
        else {
            return Ok(PushReport::default());
        };

        let mut needed_packs: Vec<ContentHash> = Vec::new();
        let mut seen_packs: HashSet<ContentHash> = HashSet::new();
        let mut needed_chunks: Vec<ContentHash> = Vec::new();
        let mut seen_chunks: HashSet<ContentHash> = HashSet::new();

        for ev in &drained.segment.events {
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

        let mut packs_to_upload: Vec<(ContentHash, Vec<u8>)> = Vec::new();
        let mut packs_skipped_cached = 0usize;
        for pack_hash in needed_packs {
            if db.has_remote_object(remote_name, "pack", pack_hash.as_str())? {
                packs_skipped_cached += 1;
                continue;
            }
            let Some(wire) = cas.read_pack_wire(pack_hash.as_str())? else {
                return Err(StorageError::NotFound {
                    key: layout::pack_key(&pack_hash),
                });
            };
            packs_to_upload.push((pack_hash, wire));
        }

        let mut chunks_to_upload: Vec<(ContentHash, Vec<u8>)> = Vec::new();
        let mut chunks_skipped_cached = 0usize;
        for chunk_hash in needed_chunks {
            if db.has_remote_object(remote_name, "chunk", chunk_hash.as_str())? {
                chunks_skipped_cached += 1;
                continue;
            }
            // If a forked head carries forward a remote chunk not yet hydrated locally, skip
            // uploading it (it already exists on the remote).
            if let Some(wire) = cas.read_chunk_wire(chunk_hash.as_str())? {
                chunks_to_upload.push((chunk_hash, wire));
            }
        }

        let uploaded_pack_meta: Vec<(String, u64)> = packs_to_upload
            .iter()
            .map(|(h, b)| (h.to_string(), b.len() as u64))
            .collect();
        let uploaded_chunk_meta: Vec<(String, u64)> = chunks_to_upload
            .iter()
            .map(|(h, b)| (h.to_string(), b.len() as u64))
            .collect();

        let events_pushed = drained.segment.events.len();
        let detailed_ack = self
            .catalog
            .push_events_detailed(PushBatch {
                writer_device_id: opts.writer_device_id.clone(),
                events: drained.segment.events,
                packs: packs_to_upload,
                chunks: chunks_to_upload,
            })
            .await?;

        let now_iso = Utc::now().to_rfc3339();
        let wal_cursor = (!detailed_ack.ack.cursor_value.is_empty())
            .then(|| detailed_ack.ack.cursor_value.clone());

        db.with_immediate_tx(|tx| {
            for (hash, wire_len) in &uploaded_pack_meta {
                tx.upsert_remote_object(&RemoteObjectRecord {
                    remote_name: remote_name.to_string(),
                    object_kind: "pack".to_string(),
                    object_hash: hash.clone(),
                    wire_bytes: *wire_len,
                    synced_at: now_iso.clone(),
                })?;
            }
            for (hash, wire_len) in &uploaded_chunk_meta {
                tx.upsert_remote_object(&RemoteObjectRecord {
                    remote_name: remote_name.to_string(),
                    object_kind: "chunk".to_string(),
                    object_hash: hash.clone(),
                    wire_bytes: *wire_len,
                    synced_at: now_iso.clone(),
                })?;
            }
            if let Some(ref wal_name) = wal_cursor {
                tx.upsert_remote_object(&RemoteObjectRecord {
                    remote_name: remote_name.to_string(),
                    object_kind: "wal".to_string(),
                    object_hash: wal_name.clone(),
                    wire_bytes: 0,
                    synced_at: now_iso.clone(),
                })?;

                // Advance our own writer cursor so we don't re-pull our own WAL on next pull.
                let prev = tx.get_sync_cursor(remote_name, "writer_wal", &opts.writer_device_id)?;
                if prev.as_ref().is_none_or(|c| wal_name > &c.cursor_value) {
                    tx.upsert_sync_cursor(&SyncCursorRecord {
                        remote_name: remote_name.to_string(),
                        scope_type: "writer_wal".to_string(),
                        scope_key: opts.writer_device_id.clone(),
                        cursor_value: wal_name.clone(),
                        updated_at: now_iso.clone(),
                    })?;
                }
            }
            tx.mark_outbox_events_uploaded(&drained.outbox_event_ids, remote_name, &now_iso)?;
            Ok(())
        })?;

        Ok(PushReport {
            events_pushed,
            packs_uploaded: uploaded_pack_meta.len(),
            packs_skipped_cached,
            chunks_uploaded: uploaded_chunk_meta.len(),
            chunks_skipped_cached,
            wire_bytes_uploaded: detailed_ack.wire_bytes_uploaded,
            wal_cursor,
        })
    }

    /// Loads `sync_cursors` from `db`, pulls delta events from the remote, fetches missing text
    /// Turn `.hpack`s (for instant local FTS5 search), optionally fetches mirror chunks in
    /// [`HydrationMode::Eager`], replays idempotently via `apply_hwal_segment_with_cas`, and
    /// persists updated cursors.
    pub async fn pull_and_apply(
        &self,
        db: &V2Database,
        cas: &LocalCasStore,
        clock: &HlcClock,
        remote_name: &str,
        hydration_mode: HydrationMode,
    ) -> StorageResult<PullReport> {
        let cursors = load_cursor_set(db, remote_name)?;
        let pulled = self.catalog.pull_events_detailed(&cursors).await?;

        let mut report = PullReport {
            events_pulled: pulled.events.len(),
            hydration_mode,
            ..PullReport::default()
        };

        // 1. Collect all referenced packs and chunks from pulled HeadAdvance events
        let mut all_packs: BTreeSet<ContentHash> = BTreeSet::new();
        let mut all_chunks: BTreeSet<ContentHash> = BTreeSet::new();
        for item in &pulled.events {
            if let HwalEventPayload::HeadAdvance {
                pack_hash,
                required_chunks,
                ..
            } = &item.event.payload
            {
                all_packs.insert(pack_hash.clone());
                all_chunks.extend(required_chunks.iter().cloned());
            }
        }

        // 2. Always fetch missing text Turn `.hpack`s concurrently (enables instant FTS5 search!)
        let missing_packs: Vec<String> = all_packs
            .iter()
            .filter(|h| !cas.has_pack(h.as_str()))
            .map(ToString::to_string)
            .collect();

        let fetched_packs: Vec<(String, Vec<u8>)> = stream::iter(missing_packs)
            .map(|pack_hash| async move {
                let wire = self.catalog.fetch_pack(&pack_hash).await?;
                Ok::<(String, Vec<u8>), StorageError>((pack_hash, wire))
            })
            .buffer_unordered(self.catalog.concurrency())
            .try_collect()
            .await?;

        let now_iso = Utc::now().to_rfc3339();
        let mut downloaded_pack_records: Vec<(String, u64)> = Vec::with_capacity(fetched_packs.len());
        for (pack_hash, wire) in fetched_packs {
            let receipt = cas.put_pack_wire(&pack_hash, &wire)?;
            downloaded_pack_records.push((pack_hash, receipt.wire_bytes));
            report.packs_downloaded += 1;
        }

        // 3. In Eager mode, immediately download all missing chunks; in OnDemand mode (default,
        // ADR-6), download ZERO mirror chunks so `local_chunks.cached_locally = 0` and
        // `session_heads.native_mirror_hydrated = 0`!
        let mut downloaded_chunk_records: Vec<(ContentHash, u64, u64)> = Vec::new();
        if hydration_mode == HydrationMode::Eager {
            let missing_chunks: Vec<String> = all_chunks
                .iter()
                .filter(|h| !cas.has_chunk(h.as_str()))
                .map(ToString::to_string)
                .collect();
            if !missing_chunks.is_empty() {
                let fetched_chunks = self.catalog.fetch_chunks(&missing_chunks).await?;
                for (chunk_hash, wire) in fetched_chunks {
                    let rec = cas.put_chunk_wire(&chunk_hash, &wire)?;
                    downloaded_chunk_records.push((rec.chunk_hash, rec.raw_bytes, rec.wire_bytes));
                    report.chunks_downloaded += 1;
                }
            }
        }

        // 4. Replay events via `huma_core::wal::apply_hwal_segment_with_cas` in FK-safe order
        // while preserving each HeadAdvance's exact `writer_device_id`!
        if !pulled.events.is_empty() {
            let segments = build_replay_segments(pulled.events)?;
            for seg in &segments {
                let apply_rep = apply_hwal_segment_with_cas(db, seg, clock, Some(cas))?;
                report.turns_indexed += apply_rep.turns_indexed_from_packs;
                report.snapshots_indexed += apply_rep.snapshots_indexed_from_packs;
                report.heads_advanced += apply_rep.heads_advanced;
                report.drift_warnings.extend(apply_rep.drift_warnings);
            }
        }

        // 5. Persist Eager chunk metadata, remote_objects cache, and updated sync_cursors atomically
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
                    remote_name: remote_name.to_string(),
                    object_kind: "chunk".to_string(),
                    object_hash: chunk_hash.to_string(),
                    wire_bytes: *wire_bytes,
                    synced_at: now_iso.clone(),
                })?;
            }

            // Record ALL known remote packs & chunks so we never re-upload objects fetched/seen from remote
            for (pack_hash, wire_bytes) in &downloaded_pack_records {
                tx.upsert_remote_object(&RemoteObjectRecord {
                    remote_name: remote_name.to_string(),
                    object_kind: "pack".to_string(),
                    object_hash: pack_hash.clone(),
                    wire_bytes: *wire_bytes,
                    synced_at: now_iso.clone(),
                })?;
            }
            for pack_hash in &all_packs {
                if !tx.has_remote_object(remote_name, "pack", pack_hash.as_str())? {
                    tx.upsert_remote_object(&RemoteObjectRecord {
                        remote_name: remote_name.to_string(),
                        object_kind: "pack".to_string(),
                        object_hash: pack_hash.to_string(),
                        wire_bytes: 0,
                        synced_at: now_iso.clone(),
                    })?;
                }
            }
            for chunk_hash in &all_chunks {
                if !tx.has_remote_object(remote_name, "chunk", chunk_hash.as_str())? {
                    tx.upsert_remote_object(&RemoteObjectRecord {
                        remote_name: remote_name.to_string(),
                        object_kind: "chunk".to_string(),
                        object_hash: chunk_hash.to_string(),
                        wire_bytes: 0,
                        synced_at: now_iso.clone(),
                    })?;
                }
            }

            if let Some(ref ep) = pulled.updated_cursors.epoch_cursor {
                tx.upsert_sync_cursor(&SyncCursorRecord {
                    remote_name: remote_name.to_string(),
                    scope_type: "epoch".to_string(),
                    scope_key: "latest".to_string(),
                    cursor_value: ep.clone(),
                    updated_at: now_iso.clone(),
                })?;
            }
            for (writer, wal_name) in &pulled.updated_cursors.writer_cursors {
                tx.upsert_sync_cursor(&SyncCursorRecord {
                    remote_name: remote_name.to_string(),
                    scope_type: "writer_wal".to_string(),
                    scope_key: writer.clone(),
                    cursor_value: wal_name.clone(),
                    updated_at: now_iso.clone(),
                })?;
            }
            for (proj, seq) in &pulled.updated_cursors.server_project_cursors {
                tx.upsert_sync_cursor(&SyncCursorRecord {
                    remote_name: remote_name.to_string(),
                    scope_type: "server_project".to_string(),
                    scope_key: proj.clone(),
                    cursor_value: seq.clone(),
                    updated_at: now_iso.clone(),
                })?;
            }

            Ok(())
        })?;

        Ok(report)
    }

    /// Lazily fetches ONLY the missing chunks required by `(session_id, head_id)`'s latest
    /// snapshot, verifies SHA-256 integrity, persists them to `LocalCasStore`, and marks
    /// `local_chunks.cached_locally = 1` and `session_heads.native_mirror_hydrated = 1`.
    pub async fn hydrate_head_on_demand(
        &self,
        db: &V2Database,
        cas: &LocalCasStore,
        remote_name: &str,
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

        let mut missing = Vec::new();
        let mut chunks_already_local = 0usize;
        for ch in &all_chunk_hashes {
            if cas.has_chunk(ch.as_str()) {
                chunks_already_local += 1;
            } else {
                missing.push(ch.to_string());
            }
        }

        let mut bytes_fetched = 0u64;
        let mut persisted_chunks: Vec<(ContentHash, u64, u64)> = Vec::new();
        if !missing.is_empty() {
            let fetched = self.catalog.fetch_chunks(&missing).await?;
            for (chunk_hash_str, wire_bytes) in fetched {
                let rec = cas.put_chunk_wire(&chunk_hash_str, &wire_bytes)?;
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
                    remote_name: remote_name.to_string(),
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

    /// Runs a clean bidirectional Mode A sync cycle (`pull_and_apply` followed by `push_pending`).
    pub async fn sync_bidirectional(
        &self,
        db: &V2Database,
        cas: &LocalCasStore,
        clock: &HlcClock,
        remote_name: &str,
        hydration_mode: HydrationMode,
        push_opts: &PushOptions,
    ) -> StorageResult<BidirectionalSyncReport> {
        let pull = self
            .pull_and_apply(db, cas, clock, remote_name, hydration_mode)
            .await?;
        let push = self.push_pending(db, cas, remote_name, push_opts).await?;
        Ok(BidirectionalSyncReport { pull, push })
    }
}

fn load_cursor_set(db: &V2Database, remote_name: &str) -> StorageResult<SyncCursorSet> {
    let rows = db.list_sync_cursors(remote_name)?;
    let mut set = SyncCursorSet::default();
    for row in rows {
        match row.scope_type.as_str() {
            "epoch" => set.epoch_cursor = Some(row.cursor_value),
            "writer_wal" => {
                set.writer_cursors.insert(row.scope_key, row.cursor_value);
            }
            "server_project" => {
                set.server_project_cursors
                    .insert(row.scope_key, row.cursor_value);
            }
            _ => {}
        }
    }
    Ok(set)
}

/// Groups pulled events into FK-safe [`HwalSegment`]s while preserving exact per-head
/// `writer_device_id` attribution on every `HeadAdvance` event.
fn build_replay_segments(events: Vec<PulledEventWithWriter>) -> StorageResult<Vec<HwalSegment>> {
    let mut meta_events = Vec::new();
    let mut head_events = Vec::new();
    let mut tag_events = Vec::new();

    for item in events {
        match item.event.payload {
            HwalEventPayload::ProjectUpsert { .. } | HwalEventPayload::SessionUpsert { .. } => {
                meta_events.push(item.event);
            }
            HwalEventPayload::HeadAdvance { .. } => {
                head_events.push(item);
            }
            HwalEventPayload::TagDelta { .. } => {
                tag_events.push(item.event);
            }
        }
    }

    let mut segments = Vec::new();
    if !meta_events.is_empty() {
        segments.push(HwalSegment::new("sync-meta", meta_events)?);
    }

    // Batch consecutive HeadAdvance events that share the same writer_device_id (preserving global HLC order).
    let mut current_writer: Option<String> = None;
    let mut current_batch = Vec::new();
    for item in head_events {
        let same = current_writer
            .as_deref()
            .is_some_and(|w| w == item.writer_device_id);
        if !same && !current_batch.is_empty() {
            let writer = current_writer.take().unwrap_or_else(|| "remote".to_string());
            segments.push(HwalSegment::new(writer, std::mem::take(&mut current_batch))?);
        }
        if current_writer.is_none() {
            current_writer = Some(item.writer_device_id);
        }
        current_batch.push(item.event);
    }
    if !current_batch.is_empty() {
        let writer = current_writer.unwrap_or_else(|| "remote".to_string());
        segments.push(HwalSegment::new(writer, current_batch)?);
    }

    if !tag_events.is_empty() {
        segments.push(HwalSegment::new("sync-tags", tag_events)?);
    }

    Ok(segments)
}
