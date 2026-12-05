//! High-level Mode A Sync Engine bridging [`V2Database`], [`LocalCasStore`], [`ModeACatalog`],
//! and [`HlcClock`] (`ARCHITECTURE_V2.md` §5.2, ADR-5, ADR-6).

use crate::mode_a::catalog::{normalize_loc_kind, ModeACatalog, PulledEventWithWriter};
use crate::mode_a::layout;
use crate::{PushBatch, StorageError, StorageResult, SyncCatalog, SyncCursorSet};
use chrono::Utc;
use futures_util::stream::{self, StreamExt, TryStreamExt};
use huma_core::cas::{CasStore, LocalCasStore};
use huma_core::db::{LocalChunkRecord, RemoteObjectRecord, SyncCursorRecord, V2Database};
use huma_core::hlc::{HlcClock, HlcDriftWarning};
use huma_core::ids::{ContentHash, HeadId, SessionId};
use huma_core::model::{ArtifactKind, DlpStatus, HwalEvent, HwalEventPayload, HwalSegment};
use huma_core::packfile::{PackClass, PackObjectKind, PackObjectLoc};
use huma_core::wal::{apply_hwal_segment_with_cas, drain_outbox_to_hwal};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::sync::Arc;
use uuid::Uuid;

/// Default maximum unique uncached CAS objects (packs + chunks) per committed upload wave when
/// `HPAK1` packfile bundling is enabled (`use_packfiles == true`).
pub const DEFAULT_MAX_WAVE_OBJECTS: usize = 1024;

/// Default maximum aggregate CAS wire bytes per committed upload wave (12 MiB, proxy-safe).
pub const DEFAULT_MAX_WAVE_BYTES: u64 = 12 * 1024 * 1024;

/// Default maximum outbox events per committed upload wave when `HPAK1` packfiles are enabled.
pub const DEFAULT_MAX_EVENTS_PER_WAVE: usize = 1024;

/// Legacy (`v2.0.x`) per-wave unique object cap used when `use_packfiles == false`.
pub const LEGACY_MAX_WAVE_OBJECTS: usize = 32;

/// Legacy (`v2.0.x`) per-wave outbox event cap used when `use_packfiles == false`.
pub const LEGACY_MAX_EVENTS_PER_WAVE: usize = 40;

/// Maximum number of `.hpak` packfiles fetched in a single `ObjectStore::get_many` wave during
/// pull / hydration to keep peak RAM bounded while minimizing `rclone copy` invocations.
pub const DEFAULT_PULL_PACKFILE_WAVE_COUNT: usize = 64;

/// Soft aggregate byte cap (64 MiB) for a single `ObjectStore::get_many` packfile download wave.
pub const DEFAULT_PULL_PACKFILE_WAVE_BYTES: u64 = 64 * 1024 * 1024;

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

/// Live upload progress snapshot emitted wave-by-wave during [`ModeASyncEngine::push_pending`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PushProgress {
    pub remote_name: String,
    /// Current push stage: `"preparing"`, `"uploading"`, or `"committing"`.
    pub stage: String,
    pub completed_objects: usize,
    pub total_objects: usize,
    pub completed_bytes: u64,
    pub total_bytes: u64,
    pub completed_events: usize,
    pub total_events: usize,
    pub wave_index: usize,
    pub total_waves: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Optional live progress listener invoked during [`ModeASyncEngine::push_pending`].
pub type PushProgressCallback = Arc<dyn Fn(PushProgress) + Send + Sync>;

/// Options for [`ModeASyncEngine::push_pending`].
#[derive(Clone)]
pub struct PushOptions {
    pub writer_device_id: String,
    /// Maximum total outbox events to push in one [`ModeASyncEngine::push_pending`] call.
    /// `0` (default) drains all pending outbox events across durable committed waves.
    pub batch_limit: usize,
    /// Soft cap on unique uncached CAS objects (packs + chunks) per committed wave.
    pub max_wave_objects: usize,
    /// Soft cap on aggregate CAS wire bytes per committed wave (default: 12 MiB).
    pub max_wave_bytes: u64,
    /// Maximum outbox events per committed wave.
    pub max_events_per_wave: usize,
    /// When `true` (default, Plan C), bundles each wave's uncached `.hpack` + `TurnBlob` objects
    /// into 1 solid `Text` `.hpak` and heavy mirror chunks into 1 Range-addressable `Mirror` `.hpak`.
    /// Set to `false` to emit legacy `v2.0.x` loose `v2/objects/` files.
    pub use_packfiles: bool,
    /// Optional callback receiving live wave-by-wave [`PushProgress`] updates.
    pub on_progress: Option<PushProgressCallback>,
}

impl fmt::Debug for PushOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PushOptions")
            .field("writer_device_id", &self.writer_device_id)
            .field("batch_limit", &self.batch_limit)
            .field("max_wave_objects", &self.max_wave_objects)
            .field("max_wave_bytes", &self.max_wave_bytes)
            .field("max_events_per_wave", &self.max_events_per_wave)
            .field("use_packfiles", &self.use_packfiles)
            .field("on_progress", &self.on_progress.as_ref().map(|_| "<callback>"))
            .finish()
    }
}

impl PushOptions {
    pub fn new(writer_device_id: impl Into<String>) -> Self {
        Self {
            writer_device_id: writer_device_id.into(),
            batch_limit: 0,
            max_wave_objects: DEFAULT_MAX_WAVE_OBJECTS,
            max_wave_bytes: DEFAULT_MAX_WAVE_BYTES,
            max_events_per_wave: DEFAULT_MAX_EVENTS_PER_WAVE,
            use_packfiles: true,
            on_progress: None,
        }
    }

    pub fn with_use_packfiles(mut self, use_packfiles: bool) -> Self {
        if !use_packfiles && self.use_packfiles {
            if self.max_wave_objects == DEFAULT_MAX_WAVE_OBJECTS {
                self.max_wave_objects = LEGACY_MAX_WAVE_OBJECTS;
            }
            if self.max_events_per_wave == DEFAULT_MAX_EVENTS_PER_WAVE {
                self.max_events_per_wave = LEGACY_MAX_EVENTS_PER_WAVE;
            }
        } else if use_packfiles && !self.use_packfiles {
            if self.max_wave_objects == LEGACY_MAX_WAVE_OBJECTS {
                self.max_wave_objects = DEFAULT_MAX_WAVE_OBJECTS;
            }
            if self.max_events_per_wave == LEGACY_MAX_EVENTS_PER_WAVE {
                self.max_events_per_wave = DEFAULT_MAX_EVENTS_PER_WAVE;
            }
        }
        self.use_packfiles = use_packfiles;
        self
    }

    pub fn with_batch_limit(mut self, batch_limit: usize) -> Self {
        self.batch_limit = batch_limit;
        self
    }

    pub fn with_max_wave_objects(mut self, max_wave_objects: usize) -> Self {
        self.max_wave_objects = max_wave_objects.max(1);
        self
    }

    pub fn with_max_wave_bytes(mut self, max_wave_bytes: u64) -> Self {
        self.max_wave_bytes = max_wave_bytes.max(1);
        self
    }

    pub fn with_max_events_per_wave(mut self, max_events_per_wave: usize) -> Self {
        self.max_events_per_wave = max_events_per_wave.max(1);
        self
    }

    pub fn with_progress(mut self, cb: PushProgressCallback) -> Self {
        self.on_progress = Some(cb);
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
    /// `db.remote_objects` cache (**ZERO remote `exists()` calls!**), partitions pending work into
    /// bounded durable waves, uploads each wave via [`ModeACatalog::push_events_detailed`] (batch
    /// `put_many` + `.hwal` + `cursor.json`), and **immediately commits** each wave to SQLite so
    /// interrupted pushes resume from the next uncommitted wave with zero redundant uploads.
    pub async fn push_pending(
        &self,
        db: &V2Database,
        cas: &LocalCasStore,
        remote_name: &str,
        opts: &PushOptions,
    ) -> StorageResult<PushReport> {
        let _ = huma_core::repair_missing_local_packs(db, cas, Some(remote_name))?;
        let fetch_limit = if opts.batch_limit == 0 {
            usize::MAX
        } else {
            opts.batch_limit
        };
        let Some(drained) =
            drain_outbox_to_hwal(db, &opts.writer_device_id, remote_name, fetch_limit)?
        else {
            return Ok(PushReport::default());
        };

        let max_events = opts.max_events_per_wave.max(1);
        let max_objects = opts.max_wave_objects.max(1);
        let max_bytes = opts.max_wave_bytes.max(1);

        #[derive(Default)]
        struct PlannedWave {
            events: Vec<HwalEvent>,
            outbox_event_ids: Vec<Uuid>,
            packs: Vec<(ContentHash, u64)>,
            chunks: Vec<(ContentHash, u64)>,
            wave_bytes: u64,
        }

        let mut waves: Vec<PlannedWave> = Vec::new();
        let mut current_wave = PlannedWave::default();
        let mut seen_packs: HashSet<ContentHash> = HashSet::new();
        let mut seen_chunks: HashSet<ContentHash> = HashSet::new();
        let mut packs_skipped_cached = 0usize;
        let mut chunks_skipped_cached = 0usize;

        for ev in drained.segment.events {
            let mut ev_packs: Vec<(ContentHash, u64)> = Vec::new();
            let mut ev_chunks: Vec<(ContentHash, u64)> = Vec::new();
            let mut ev_bytes: u64 = 0;

            if let HwalEventPayload::HeadAdvance {
                pack_hash,
                required_chunks,
                turn_blob_chunks,
                ..
            } = &ev.payload
            {
                if seen_packs.insert(pack_hash.clone()) {
                    if db.has_remote_object(remote_name, "pack", pack_hash.as_str())? {
                        packs_skipped_cached += 1;
                    } else {
                        let path = cas.pack_path(pack_hash.as_str())?;
                        let meta = std::fs::metadata(&path).map_err(|e| {
                            if e.kind() == std::io::ErrorKind::NotFound {
                                StorageError::NotFound {
                                    key: layout::pack_key(pack_hash),
                                }
                            } else {
                                StorageError::Io(e)
                            }
                        })?;
                        if !meta.is_file() {
                            return Err(StorageError::NotFound {
                                key: layout::pack_key(pack_hash),
                            });
                        }
                        let wire_len = meta.len();
                        ev_packs.push((pack_hash.clone(), wire_len));
                        ev_bytes = ev_bytes.saturating_add(wire_len);
                    }
                }
                for ch in required_chunks.iter().chain(turn_blob_chunks.iter()) {
                    if seen_chunks.insert(ch.clone()) {
                        if db.has_remote_object(remote_name, "chunk", ch.as_str())? {
                            chunks_skipped_cached += 1;
                        } else {
                            // If a forked head carries forward a remote chunk not yet hydrated
                            // locally, skip uploading it (it already exists on the remote).
                            let path = cas.chunk_path(ch.as_str())?;
                            if let Some(meta) = std::fs::metadata(&path).ok().filter(|m| m.is_file())
                            {
                                let wire_len = meta.len();
                                ev_chunks.push((ch.clone(), wire_len));
                                ev_bytes = ev_bytes.saturating_add(wire_len);
                            }
                        }
                    }
                }
            }

            let ev_objects = ev_packs.len() + ev_chunks.len();
            let cur_objects = current_wave.packs.len() + current_wave.chunks.len();
            let wave_at_object_or_byte_cap =
                cur_objects >= max_objects || current_wave.wave_bytes >= max_bytes;
            let starts_new_entity = matches!(
                ev.payload,
                HwalEventPayload::ProjectUpsert { .. } | HwalEventPayload::SessionUpsert { .. }
            );
            let would_exceed_events = current_wave.events.len() + 1 > max_events;
            let would_exceed_objects = cur_objects > 0
                && ev_objects > 0
                && cur_objects.saturating_add(ev_objects) > max_objects;
            let would_exceed_bytes = current_wave.wave_bytes > 0
                && ev_bytes > 0
                && current_wave.wave_bytes.saturating_add(ev_bytes) > max_bytes;

            // Always allow at least one event per wave even if a single session exceeds the
            // per-wave object or byte soft cap.
            if !current_wave.events.is_empty()
                && (would_exceed_events
                    || would_exceed_objects
                    || would_exceed_bytes
                    || (wave_at_object_or_byte_cap && starts_new_entity))
            {
                waves.push(std::mem::take(&mut current_wave));
            }

            current_wave.outbox_event_ids.push(ev.event_id);
            current_wave.events.push(ev);
            current_wave.packs.extend(ev_packs);
            current_wave.chunks.extend(ev_chunks);
            current_wave.wave_bytes = current_wave.wave_bytes.saturating_add(ev_bytes);
        }

        if !current_wave.events.is_empty() {
            waves.push(current_wave);
        }

        let total_waves = waves.len();
        let total_events: usize = waves.iter().map(|w| w.events.len()).sum();
        let total_objects: usize = waves.iter().map(|w| w.packs.len() + w.chunks.len()).sum();
        let total_bytes: u64 = waves.iter().map(|w| w.wave_bytes).sum();

        let emit_progress = |progress: PushProgress| {
            if let Some(ref cb) = opts.on_progress {
                cb(progress);
            }
        };

        emit_progress(PushProgress {
            remote_name: remote_name.to_string(),
            stage: "preparing".to_string(),
            completed_objects: 0,
            total_objects,
            completed_bytes: 0,
            total_bytes,
            completed_events: 0,
            total_events,
            wave_index: 0,
            total_waves,
            detail: Some(format!(
                "Prepared {total_waves} waves ({total_objects} objects, {total_events} events)"
            )),
        });

        let mut completed_objects = 0usize;
        let mut completed_bytes = 0u64;
        let mut completed_events = 0usize;
        let mut total_packs_uploaded = 0usize;
        let mut total_chunks_uploaded = 0usize;
        let mut total_wire_bytes_uploaded = 0u64;
        let mut last_wal_cursor: Option<String> = None;

        for (idx, wave) in waves.into_iter().enumerate() {
            let wave_num = idx + 1;
            let wave_obj_count = wave.packs.len() + wave.chunks.len();
            let wave_event_count = wave.events.len();

            let mut packs_to_upload: Vec<(ContentHash, Vec<u8>)> =
                Vec::with_capacity(wave.packs.len());
            let mut uploaded_pack_meta: Vec<(String, u64)> = Vec::with_capacity(wave.packs.len());
            for (pack_hash, _) in &wave.packs {
                let Some(wire) = cas.read_pack_wire(pack_hash.as_str())? else {
                    return Err(StorageError::NotFound {
                        key: layout::pack_key(pack_hash),
                    });
                };
                uploaded_pack_meta.push((pack_hash.to_string(), wire.len() as u64));
                packs_to_upload.push((pack_hash.clone(), wire));
            }

            let mut chunks_to_upload: Vec<(ContentHash, Vec<u8>)> =
                Vec::with_capacity(wave.chunks.len());
            let mut uploaded_chunk_meta: Vec<(String, u64)> = Vec::with_capacity(wave.chunks.len());
            for (chunk_hash, _) in &wave.chunks {
                if let Some(wire) = cas.read_chunk_wire(chunk_hash.as_str())? {
                    uploaded_chunk_meta.push((chunk_hash.to_string(), wire.len() as u64));
                    chunks_to_upload.push((chunk_hash.clone(), wire));
                }
            }

            emit_progress(PushProgress {
                remote_name: remote_name.to_string(),
                stage: "uploading".to_string(),
                completed_objects,
                total_objects,
                completed_bytes,
                total_bytes,
                completed_events,
                total_events,
                wave_index: wave_num,
                total_waves,
                detail: Some(format!(
                    "Uploading wave {wave_num}/{total_waves} ({wave_obj_count} objects)"
                )),
            });

            let detailed_ack = self
                .catalog
                .push_events_detailed_with_packfiles(
                    PushBatch {
                        writer_device_id: opts.writer_device_id.clone(),
                        events: wave.events,
                        packs: packs_to_upload,
                        chunks: chunks_to_upload,
                    },
                    opts.use_packfiles,
                )
                .await?;

            emit_progress(PushProgress {
                remote_name: remote_name.to_string(),
                stage: "committing".to_string(),
                completed_objects,
                total_objects,
                completed_bytes,
                total_bytes,
                completed_events,
                total_events,
                wave_index: wave_num,
                total_waves,
                detail: Some(format!("Committing wave {wave_num}/{total_waves}")),
            });

            let now_iso = Utc::now().to_rfc3339();
            let wal_cursor = (!detailed_ack.ack.cursor_value.is_empty())
                .then(|| detailed_ack.ack.cursor_value.clone());
            let mut recorded_pack_locs: HashSet<(String, String)> =
                HashSet::with_capacity(detailed_ack.uploaded_locations.len());

            db.with_immediate_tx(|tx| {
                for loc in &detailed_ack.uploaded_locations {
                    let norm_kind = normalize_loc_kind(&loc.object_kind).to_string();
                    let mut normalized_loc = loc.clone();
                    normalized_loc.object_kind = norm_kind.clone();
                    recorded_pack_locs.insert((norm_kind, loc.object_hash.clone()));
                    tx.upsert_remote_object(&RemoteObjectRecord::from_pack_loc(
                        remote_name,
                        &normalized_loc,
                        &now_iso,
                    ))?;
                }
                for (hash, wire_len) in &uploaded_pack_meta {
                    if !recorded_pack_locs.contains(&("pack".to_string(), hash.clone())) {
                        tx.upsert_remote_object(&RemoteObjectRecord::standalone(
                            remote_name,
                            "pack",
                            hash.clone(),
                            *wire_len,
                            now_iso.clone(),
                        ))?;
                    }
                }
                for (hash, wire_len) in &uploaded_chunk_meta {
                    if !recorded_pack_locs.contains(&("chunk".to_string(), hash.clone())) {
                        tx.upsert_remote_object(&RemoteObjectRecord::standalone(
                            remote_name,
                            "chunk",
                            hash.clone(),
                            *wire_len,
                            now_iso.clone(),
                        ))?;
                    }
                }
                if let Some(ref wal_name) = wal_cursor {
                    tx.upsert_remote_object(&RemoteObjectRecord::standalone(
                        remote_name,
                        "wal",
                        wal_name.clone(),
                        0,
                        now_iso.clone(),
                    ))?;

                    // Advance our own writer cursor so we don't re-pull our own WAL on next pull.
                    let prev =
                        tx.get_sync_cursor(remote_name, "writer_wal", &opts.writer_device_id)?;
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
                tx.mark_outbox_events_uploaded(&wave.outbox_event_ids, remote_name, &now_iso)?;
                Ok(())
            })?;

            completed_objects += wave_obj_count;
            completed_bytes = completed_bytes.saturating_add(wave.wave_bytes);
            completed_events += wave_event_count;
            total_packs_uploaded += uploaded_pack_meta.len();
            total_chunks_uploaded += uploaded_chunk_meta.len();
            total_wire_bytes_uploaded =
                total_wire_bytes_uploaded.saturating_add(detailed_ack.wire_bytes_uploaded);
            if wal_cursor.is_some() {
                last_wal_cursor = wal_cursor;
            }

            emit_progress(PushProgress {
                remote_name: remote_name.to_string(),
                stage: "committing".to_string(),
                completed_objects,
                total_objects,
                completed_bytes,
                total_bytes,
                completed_events,
                total_events,
                wave_index: wave_num,
                total_waves,
                detail: Some(format!(
                    "Committed wave {wave_num}/{total_waves} ({completed_objects}/{total_objects} objects)"
                )),
            });
        }

        Ok(PushReport {
            events_pushed: completed_events,
            packs_uploaded: total_packs_uploaded,
            packs_skipped_cached,
            chunks_uploaded: total_chunks_uploaded,
            chunks_skipped_cached,
            wire_bytes_uploaded: total_wire_bytes_uploaded,
            wal_cursor: last_wal_cursor,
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

        // 0. Index all discovered `PackObjectLoc`s (both `Text` AND unhydrated `Mirror`)
        let mut pulled_loc_map: HashMap<(String, String), PackObjectLoc> =
            HashMap::with_capacity(pulled.object_locations.len());
        let mut normalized_pulled_locs: Vec<PackObjectLoc> =
            Vec::with_capacity(pulled.object_locations.len());
        for mut loc in pulled.object_locations {
            let norm_kind = normalize_loc_kind(&loc.object_kind).to_string();
            loc.object_kind = norm_kind.clone();
            pulled_loc_map.insert((norm_kind, loc.object_hash.clone()), loc.clone());
            normalized_pulled_locs.push(loc);
        }

        // 1. Collect all referenced packs, disaggregated TurnBlob chunks, and mirror chunks
        let mut all_packs: BTreeSet<ContentHash> = BTreeSet::new();
        let mut all_turn_blob_chunks: BTreeSet<ContentHash> = BTreeSet::new();
        let mut all_chunks: BTreeSet<ContentHash> = BTreeSet::new();
        for item in &pulled.events {
            if let HwalEventPayload::HeadAdvance {
                pack_hash,
                required_chunks,
                turn_blob_chunks,
                ..
            } = &item.event.payload
            {
                all_packs.insert(pack_hash.clone());
                all_turn_blob_chunks.extend(turn_blob_chunks.iter().cloned());
                all_chunks.extend(required_chunks.iter().cloned());
                all_chunks.extend(turn_blob_chunks.iter().cloned());
            }
        }

        let now_iso = Utc::now().to_rfc3339();
        let mut downloaded_pack_records: Vec<(String, u64)> = Vec::new();
        let mut downloaded_chunk_records: Vec<(ContentHash, u64, u64)> = Vec::new();
        let mut fetched_text_packfiles: HashSet<String> = HashSet::new();

        // 2. Always fetch missing `.hpack` packs AND disaggregated `turn_blob_chunks` so
        //    `apply_hwal_segment_with_cas` immediately rehydrates `<<HUMA_BLOB:...>>` and indexes
        //    full FTS5 text on new devices (zero Mirror `.hpak` reads in OnDemand mode!).
        let missing_packs: Vec<String> = all_packs
            .iter()
            .filter(|h| !cas.has_pack(h.as_str()))
            .map(ToString::to_string)
            .collect();
        let missing_turn_blobs: Vec<String> = all_turn_blob_chunks
            .iter()
            .filter(|h| !cas.has_chunk(h.as_str()))
            .map(ToString::to_string)
            .collect();

        let mut text_packfiles_needed: BTreeMap<String, u64> = BTreeMap::new();
        let mut loose_packs: Vec<String> = Vec::new();
        let mut loose_turn_blobs: Vec<String> = Vec::new();
        let mut mirror_turn_blobs: Vec<PackObjectLoc> = Vec::new();

        for pack_hash in &missing_packs {
            match resolve_pack_loc(db, remote_name, &pulled_loc_map, "pack", pack_hash)? {
                Some(loc) if loc.pack_class == PackClass::Text => {
                    text_packfiles_needed
                        .entry(loc.packfile_key)
                        .or_insert_with(|| u64::from(loc.length));
                }
                _ => loose_packs.push(pack_hash.clone()),
            }
        }
        for chunk_hash in &missing_turn_blobs {
            match resolve_pack_loc(db, remote_name, &pulled_loc_map, "chunk", chunk_hash)? {
                Some(loc) if loc.pack_class == PackClass::Text => {
                    text_packfiles_needed
                        .entry(loc.packfile_key)
                        .or_insert_with(|| u64::from(loc.length));
                }
                Some(loc) if loc.pack_class == PackClass::Mirror => {
                    mirror_turn_blobs.push(loc);
                }
                _ => loose_turn_blobs.push(chunk_hash.clone()),
            }
        }

        if !text_packfiles_needed.is_empty() {
            let waves = partition_packfile_waves(
                text_packfiles_needed.into_iter().collect(),
                DEFAULT_PULL_PACKFILE_WAVE_COUNT,
                DEFAULT_PULL_PACKFILE_WAVE_BYTES,
            );
            for wave_keys in waves {
                let unpacked_batches = self.catalog.fetch_text_packfiles(&wave_keys).await?;

                for (pf_key, entries) in unpacked_batches {
                    fetched_text_packfiles.insert(pf_key);
                    for entry in entries {
                        match entry.kind {
                            PackObjectKind::Pack => {
                                if !cas.has_pack(&entry.hash) {
                                    let receipt = cas.put_pack_wire(&entry.hash, &entry.bytes)?;
                                    downloaded_pack_records.push((entry.hash, receipt.wire_bytes));
                                    report.packs_downloaded += 1;
                                }
                            }
                            PackObjectKind::TurnBlob | PackObjectKind::Chunk => {
                                if !cas.has_chunk(&entry.hash) {
                                    let rec = cas.put_chunk_wire(&entry.hash, &entry.bytes)?;
                                    downloaded_chunk_records.push((
                                        rec.chunk_hash,
                                        rec.raw_bytes,
                                        rec.wire_bytes,
                                    ));
                                    report.chunks_downloaded += 1;
                                }
                            }
                        }
                    }
                }
            }
        }

        // Legacy loose fallback for any `.hpack` or `TurnBlob` not delivered via `Text` `.hpak`
        for pack_hash in &missing_packs {
            if !cas.has_pack(pack_hash) && !loose_packs.contains(pack_hash) {
                loose_packs.push(pack_hash.clone());
            }
        }
        for chunk_hash in &missing_turn_blobs {
            if !cas.has_chunk(chunk_hash)
                && !loose_turn_blobs.contains(chunk_hash)
                && !mirror_turn_blobs.iter().any(|l| &l.object_hash == chunk_hash)
            {
                loose_turn_blobs.push(chunk_hash.clone());
            }
        }

        if !loose_packs.is_empty() {
            for wave in loose_packs.chunks(DEFAULT_PULL_PACKFILE_WAVE_COUNT) {
                let fetched_packs = self.catalog.fetch_packs(wave).await?;
                for (pack_hash, wire) in fetched_packs {
                    if !cas.has_pack(&pack_hash) {
                        let receipt = cas.put_pack_wire(&pack_hash, &wire)?;
                        downloaded_pack_records.push((pack_hash, receipt.wire_bytes));
                        report.packs_downloaded += 1;
                    }
                }
            }
        }

        if !loose_turn_blobs.is_empty() {
            for wave in loose_turn_blobs.chunks(DEFAULT_PULL_PACKFILE_WAVE_COUNT) {
                let fetched = self.catalog.fetch_chunks(wave).await?;
                for (chunk_hash, wire) in fetched {
                    if !cas.has_chunk(&chunk_hash) {
                        let rec = cas.put_chunk_wire(&chunk_hash, &wire)?;
                        downloaded_chunk_records.push((
                            rec.chunk_hash,
                            rec.raw_bytes,
                            rec.wire_bytes,
                        ));
                        report.chunks_downloaded += 1;
                    }
                }
            }
        }

        if !mirror_turn_blobs.is_empty() {
            let fetched: Vec<(String, Vec<u8>)> = stream::iter(mirror_turn_blobs)
                .map(|loc| async move {
                    let wire = self
                        .catalog
                        .fetch_mirror_chunk_range(
                            &loc.packfile_key,
                            loc.offset,
                            loc.length,
                            &loc.object_hash,
                        )
                        .await?;
                    Ok::<(String, Vec<u8>), StorageError>((loc.object_hash, wire))
                })
                .buffer_unordered(self.catalog.effective_download_concurrency())
                .try_collect()
                .await?;
            for (chunk_hash, wire) in fetched {
                let rec = cas.put_chunk_wire(&chunk_hash, &wire)?;
                downloaded_chunk_records.push((rec.chunk_hash, rec.raw_bytes, rec.wire_bytes));
                report.chunks_downloaded += 1;
            }
        }

        // 3. In Eager mode, immediately download all remaining missing chunks (grouped by Mirror
        //    `.hpak` or falling back to legacy loose chunks). In OnDemand mode (default, ADR-6),
        //    perform ZERO downloads of Mirror `.hpak` files!
        if hydration_mode == HydrationMode::Eager {
            let missing_chunks: Vec<String> = all_chunks
                .iter()
                .filter(|h| !cas.has_chunk(h.as_str()))
                .map(ToString::to_string)
                .collect();

            if !missing_chunks.is_empty() {
                let mut eager_text_packfiles: BTreeMap<String, u64> = BTreeMap::new();
                let mut eager_mirror_groups: BTreeMap<String, Vec<PackObjectLoc>> = BTreeMap::new();
                let mut eager_loose_chunks: Vec<String> = Vec::new();

                for chunk_hash in &missing_chunks {
                    match resolve_pack_loc(db, remote_name, &pulled_loc_map, "chunk", chunk_hash)? {
                        Some(loc) if loc.pack_class == PackClass::Text => {
                            if !fetched_text_packfiles.contains(&loc.packfile_key) {
                                eager_text_packfiles
                                    .entry(loc.packfile_key)
                                    .or_insert_with(|| u64::from(loc.length));
                            }
                        }
                        Some(loc) => {
                            eager_mirror_groups
                                .entry(loc.packfile_key.clone())
                                .or_default()
                                .push(loc);
                        }
                        None => eager_loose_chunks.push(chunk_hash.clone()),
                    }
                }

                if !eager_text_packfiles.is_empty() {
                    let waves = partition_packfile_waves(
                        eager_text_packfiles.into_iter().collect(),
                        DEFAULT_PULL_PACKFILE_WAVE_COUNT,
                        DEFAULT_PULL_PACKFILE_WAVE_BYTES,
                    );
                    for wave_keys in waves {
                        let unpacked = self.catalog.fetch_text_packfiles(&wave_keys).await?;
                        for (_pf_key, entries) in unpacked {
                            for entry in entries {
                                if matches!(
                                    entry.kind,
                                    PackObjectKind::Chunk | PackObjectKind::TurnBlob
                                ) && !cas.has_chunk(&entry.hash)
                                {
                                    let rec = cas.put_chunk_wire(&entry.hash, &entry.bytes)?;
                                    downloaded_chunk_records.push((
                                        rec.chunk_hash,
                                        rec.raw_bytes,
                                        rec.wire_bytes,
                                    ));
                                    report.chunks_downloaded += 1;
                                }
                            }
                        }
                    }
                }

                if !eager_mirror_groups.is_empty() {
                    let mut single_chunk_locs: Vec<PackObjectLoc> = Vec::new();
                    let mut multi_chunk_groups: Vec<(String, Vec<PackObjectLoc>)> = Vec::new();
                    for (pf_key, locs) in eager_mirror_groups {
                        if locs.len() == 1 {
                            single_chunk_locs.extend(locs);
                        } else if !locs.is_empty() {
                            multi_chunk_groups.push((pf_key, locs));
                        }
                    }

                    if !single_chunk_locs.is_empty() {
                        let fetched_ranges: Vec<(String, Vec<u8>)> =
                            stream::iter(single_chunk_locs)
                                .map(|loc| async move {
                                    let wire = self
                                        .catalog
                                        .fetch_mirror_chunk_range(
                                            &loc.packfile_key,
                                            loc.offset,
                                            loc.length,
                                            &loc.object_hash,
                                        )
                                        .await?;
                                    Ok::<(String, Vec<u8>), StorageError>((loc.object_hash, wire))
                                })
                                .buffer_unordered(self.catalog.effective_download_concurrency())
                                .try_collect()
                                .await?;

                        for (chunk_hash, wire) in fetched_ranges {
                            if !cas.has_chunk(&chunk_hash) {
                                let rec = cas.put_chunk_wire(&chunk_hash, &wire)?;
                                downloaded_chunk_records.push((
                                    rec.chunk_hash,
                                    rec.raw_bytes,
                                    rec.wire_bytes,
                                ));
                                report.chunks_downloaded += 1;
                            }
                        }
                    }

                    if !multi_chunk_groups.is_empty() {
                        let mirror_waves = partition_mirror_group_waves(
                            multi_chunk_groups,
                            DEFAULT_PULL_PACKFILE_WAVE_COUNT,
                            DEFAULT_PULL_PACKFILE_WAVE_BYTES,
                        );
                        for wave in mirror_waves {
                            let batch = self
                                .catalog
                                .fetch_mirror_packfiles_chunks(&wave)
                                .await?;
                            for (chunk_hash, wire) in batch {
                                if !cas.has_chunk(&chunk_hash) {
                                    let rec = cas.put_chunk_wire(&chunk_hash, &wire)?;
                                    downloaded_chunk_records.push((
                                        rec.chunk_hash,
                                        rec.raw_bytes,
                                        rec.wire_bytes,
                                    ));
                                    report.chunks_downloaded += 1;
                                }
                            }
                        }
                    }
                }

                for chunk_hash in &missing_chunks {
                    if !cas.has_chunk(chunk_hash) && !eager_loose_chunks.contains(chunk_hash) {
                        eager_loose_chunks.push(chunk_hash.clone());
                    }
                }

                if !eager_loose_chunks.is_empty() {
                    for wave in eager_loose_chunks.chunks(DEFAULT_PULL_PACKFILE_WAVE_COUNT) {
                        let fetched_chunks = self.catalog.fetch_chunks(wave).await?;
                        for (chunk_hash, wire) in fetched_chunks {
                            if !cas.has_chunk(&chunk_hash) {
                                let rec = cas.put_chunk_wire(&chunk_hash, &wire)?;
                                downloaded_chunk_records.push((
                                    rec.chunk_hash,
                                    rec.raw_bytes,
                                    rec.wire_bytes,
                                ));
                                report.chunks_downloaded += 1;
                            }
                        }
                    }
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

        // 5. Persist downloaded chunk metadata, ALL discovered PackObjectLocs (both Text AND
        //    unhydrated Mirror!), remote_objects cache, and updated sync_cursors atomically.
        db.with_immediate_tx(|tx| {
            // Persist discovered packfile locators first so even unhydrated Mirror chunks have
            // exact `(packfile_key, offset, length, pack_class)` ready for Range hydration.
            for loc in &normalized_pulled_locs {
                tx.upsert_remote_object(&RemoteObjectRecord::from_pack_loc(
                    remote_name,
                    loc,
                    &now_iso,
                ))?;
            }

            for (chunk_hash, raw_bytes, wire_bytes) in &downloaded_chunk_records {
                tx.upsert_local_chunk(&LocalChunkRecord {
                    chunk_hash: chunk_hash.clone(),
                    raw_bytes: *raw_bytes,
                    wire_bytes: *wire_bytes,
                    cached_locally: true,
                    last_accessed_at: now_iso.clone(),
                    created_at: now_iso.clone(),
                })?;
                tx.upsert_remote_object(&RemoteObjectRecord::standalone(
                    remote_name,
                    "chunk",
                    chunk_hash.to_string(),
                    *wire_bytes,
                    now_iso.clone(),
                ))?;
            }

            // Record ALL known remote packs & chunks so we never re-upload objects fetched/seen from remote
            for (pack_hash, wire_bytes) in &downloaded_pack_records {
                tx.upsert_remote_object(&RemoteObjectRecord::standalone(
                    remote_name,
                    "pack",
                    pack_hash.clone(),
                    *wire_bytes,
                    now_iso.clone(),
                ))?;
            }
            for pack_hash in &all_packs {
                if !tx.has_remote_object(remote_name, "pack", pack_hash.as_str())? {
                    tx.upsert_remote_object(&RemoteObjectRecord::standalone(
                        remote_name,
                        "pack",
                        pack_hash.to_string(),
                        0,
                        now_iso.clone(),
                    ))?;
                }
            }
            for chunk_hash in &all_chunks {
                if !tx.has_remote_object(remote_name, "chunk", chunk_hash.as_str())? {
                    tx.upsert_remote_object(&RemoteObjectRecord::standalone(
                        remote_name,
                        "chunk",
                        chunk_hash.to_string(),
                        0,
                        now_iso.clone(),
                    ))?;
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

    /// Convenience alias for [`ModeASyncEngine::hydrate_head_on_demand`].
    pub async fn hydrate_head(
        &self,
        db: &V2Database,
        cas: &LocalCasStore,
        remote_name: &str,
        session_id: SessionId,
        head_id: &HeadId,
    ) -> StorageResult<HydrateHeadReport> {
        self.hydrate_head_on_demand(db, cas, remote_name, session_id, head_id)
            .await
    }

    /// Lazily fetches ONLY the missing chunks required by `(session_id, head_id)`'s latest
    /// snapshot — using zero-read-amplification `ObjectStore::get_range` for `Mirror` packfiles,
    /// single-GET cached unpack for `Text` packfiles, and seamless legacy fallback for loose
    /// `v2/objects/chunks/` blobs — verifies SHA-256 integrity, persists them to `LocalCasStore`,
    /// and marks `local_chunks.cached_locally = 1` and `session_heads.native_mirror_hydrated = 1`.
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

        let mut missing: Vec<ContentHash> = Vec::new();
        let mut chunks_already_local = 0usize;
        for ch in &all_chunk_hashes {
            if cas.has_chunk(ch.as_str()) {
                chunks_already_local += 1;
            } else {
                missing.push(ch.clone());
            }
        }

        let mut bytes_fetched = 0u64;
        let mut persisted_chunks: Vec<(ContentHash, u64, u64)> = Vec::new();
        if !missing.is_empty() {
            let mut text_packfile_targets: BTreeMap<String, (u64, HashSet<String>)> =
                BTreeMap::new();
            let mut mirror_range_targets: Vec<(String, u64, u32, String)> = Vec::new();
            let mut loose_targets: Vec<String> = Vec::new();

            for ch in &missing {
                let hash_str = ch.to_string();
                let loc = db.get_remote_object(remote_name, "chunk", &hash_str)?;
                if let Some(rec) = loc {
                    if let (Some(key), Some(off), Some(len)) =
                        (rec.packfile_key, rec.pack_offset, rec.pack_length)
                    {
                        if rec.pack_class == Some(PackClass::Text) {
                            text_packfile_targets
                                .entry(key)
                                .or_insert_with(|| (u64::from(len), HashSet::new()))
                                .1
                                .insert(hash_str);
                        } else {
                            mirror_range_targets.push((key, off, len, hash_str));
                        }
                        continue;
                    }
                }
                loose_targets.push(hash_str);
            }

            // 1. Fetch each distinct `Text` `.hpak` ONCE per call in bounded batch waves via
            //    `ObjectStore::get_many`.
            if !text_packfile_targets.is_empty() {
                let sized_keys: Vec<(String, u64)> = text_packfile_targets
                    .iter()
                    .map(|(k, (sz, _))| (k.clone(), *sz))
                    .collect();
                let waves = partition_packfile_waves(
                    sized_keys,
                    DEFAULT_PULL_PACKFILE_WAVE_COUNT,
                    DEFAULT_PULL_PACKFILE_WAVE_BYTES,
                );
                for wave_keys in waves {
                    let unpacked = self.catalog.fetch_text_packfiles(&wave_keys).await?;
                    for (pf_key, entries) in unpacked {
                        let Some((_, wanted)) = text_packfile_targets.get(&pf_key) else {
                            continue;
                        };
                        for entry in entries {
                            if matches!(
                                entry.kind,
                                PackObjectKind::Chunk | PackObjectKind::TurnBlob
                            ) && wanted.contains(&entry.hash)
                                && !cas.has_chunk(&entry.hash)
                            {
                                let rec = cas.put_chunk_wire(&entry.hash, &entry.bytes)?;
                                bytes_fetched += rec.wire_bytes;
                                persisted_chunks.push((
                                    rec.chunk_hash,
                                    rec.raw_bytes,
                                    rec.wire_bytes,
                                ));
                            }
                        }
                    }
                }
            }

            // 2. Fetch `Mirror` packfile chunks via true `ObjectStore::get_range` (ZERO full-pack download!).
            if !mirror_range_targets.is_empty() {
                let fetched_ranges: Vec<(String, Vec<u8>)> = stream::iter(mirror_range_targets)
                    .map(|(pf_key, off, len, hash_str)| async move {
                        let wire = self
                            .catalog
                            .fetch_mirror_chunk_range(&pf_key, off, len, &hash_str)
                            .await?;
                        Ok::<(String, Vec<u8>), StorageError>((hash_str, wire))
                    })
                    .buffer_unordered(self.catalog.effective_download_concurrency())
                    .try_collect()
                    .await?;

                for (chunk_hash_str, wire_bytes) in fetched_ranges {
                    let rec = cas.put_chunk_wire(&chunk_hash_str, &wire_bytes)?;
                    bytes_fetched += rec.wire_bytes;
                    persisted_chunks.push((rec.chunk_hash, rec.raw_bytes, rec.wire_bytes));
                }
            }

            // 3. Seamless fallback for legacy loose `v2/objects/chunks/` blobs
            for ch in &missing {
                let hs = ch.to_string();
                if !cas.has_chunk(&hs) && !loose_targets.contains(&hs) {
                    loose_targets.push(hs);
                }
            }
            if !loose_targets.is_empty() {
                for wave in loose_targets.chunks(DEFAULT_PULL_PACKFILE_WAVE_COUNT) {
                    let fetched = self.catalog.fetch_chunks(wave).await?;
                    for (chunk_hash_str, wire_bytes) in fetched {
                        if !cas.has_chunk(&chunk_hash_str) {
                            let rec = cas.put_chunk_wire(&chunk_hash_str, &wire_bytes)?;
                            bytes_fetched += rec.wire_bytes;
                            persisted_chunks.push((rec.chunk_hash, rec.raw_bytes, rec.wire_bytes));
                        }
                    }
                }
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
                tx.upsert_remote_object(&RemoteObjectRecord::standalone(
                    remote_name,
                    "chunk",
                    chunk_hash.to_string(),
                    *wire_bytes,
                    now_iso.clone(),
                ))?;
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

fn partition_packfile_waves(
    items: Vec<(String, u64)>,
    max_count: usize,
    max_bytes: u64,
) -> Vec<Vec<String>> {
    let max_count = max_count.max(1);
    let max_bytes = max_bytes.max(1);
    let mut waves: Vec<Vec<String>> = Vec::new();
    let mut cur_wave: Vec<String> = Vec::new();
    let mut cur_bytes: u64 = 0;

    for (key, est_bytes) in items {
        if !cur_wave.is_empty()
            && (cur_wave.len() >= max_count
                || (cur_bytes > 0
                    && est_bytes > 0
                    && cur_bytes.saturating_add(est_bytes) > max_bytes))
        {
            waves.push(std::mem::take(&mut cur_wave));
            cur_bytes = 0;
        }
        cur_bytes = cur_bytes.saturating_add(est_bytes);
        cur_wave.push(key);
    }
    if !cur_wave.is_empty() {
        waves.push(cur_wave);
    }
    waves
}

fn partition_mirror_group_waves(
    groups: Vec<(String, Vec<PackObjectLoc>)>,
    max_count: usize,
    max_bytes: u64,
) -> Vec<Vec<(String, Vec<PackObjectLoc>)>> {
    let max_count = max_count.max(1);
    let max_bytes = max_bytes.max(1);
    let mut waves: Vec<Vec<(String, Vec<PackObjectLoc>)>> = Vec::new();
    let mut cur_wave: Vec<(String, Vec<PackObjectLoc>)> = Vec::new();
    let mut cur_bytes: u64 = 0;

    for (pf_key, locs) in groups {
        let est_bytes = locs
            .iter()
            .map(|l| l.offset.saturating_add(u64::from(l.length)))
            .max()
            .unwrap_or(0);
        if !cur_wave.is_empty()
            && (cur_wave.len() >= max_count
                || (cur_bytes > 0
                    && est_bytes > 0
                    && cur_bytes.saturating_add(est_bytes) > max_bytes))
        {
            waves.push(std::mem::take(&mut cur_wave));
            cur_bytes = 0;
        }
        cur_bytes = cur_bytes.saturating_add(est_bytes);
        cur_wave.push((pf_key, locs));
    }
    if !cur_wave.is_empty() {
        waves.push(cur_wave);
    }
    waves
}

fn resolve_pack_loc(
    db: &V2Database,
    remote_name: &str,
    pulled_loc_map: &HashMap<(String, String), PackObjectLoc>,
    object_kind: &str,
    object_hash: &str,
) -> StorageResult<Option<PackObjectLoc>> {
    if let Some(loc) = pulled_loc_map.get(&(object_kind.to_string(), object_hash.to_string())) {
        return Ok(Some(loc.clone()));
    }
    if let Some(rec) = db.get_remote_object(remote_name, object_kind, object_hash)? {
        if let (Some(packfile_key), Some(offset), Some(length), Some(pack_class)) = (
            rec.packfile_key,
            rec.pack_offset,
            rec.pack_length,
            rec.pack_class,
        ) {
            return Ok(Some(PackObjectLoc {
                object_kind: object_kind.to_string(),
                object_hash: object_hash.to_string(),
                packfile_key,
                offset,
                length,
                pack_class,
                wire_bytes: rec.wire_bytes,
            }));
        }
    }
    Ok(None)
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
