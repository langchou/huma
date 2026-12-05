//! High-level Mode A Sync Engine bridging [`V2Database`], [`LocalCasStore`], [`ModeACatalog`],
//! and [`HlcClock`] (`ARCHITECTURE_V2.md` §5.2, ADR-5, ADR-6).

use crate::mode_a::catalog::{
    infer_writer_from_event, normalize_loc_kind, MirrorPackfileFetchGroup, ModeACatalog,
    PulledEventWithWriter, PulledWalSegment,
};
use crate::mode_a::layout::{self, EpochDocument};
use crate::{PushBatch, RemoteKind, StorageError, StorageResult, SyncCatalog, SyncCursorSet};
use chrono::Utc;
use futures_util::stream::{self, StreamExt, TryStreamExt};
use huma_core::cas::{CasStore, LocalCasStore};
use huma_core::db::{LocalChunkRecord, RemoteObjectRecord, SyncCursorRecord, V2Database};
use huma_core::hlc::{HlcClock, HlcDriftWarning};
use huma_core::ids::{ContentHash, HeadId, ProjectId, SessionId};
use huma_core::model::{ArtifactKind, DlpStatus, HwalEvent, HwalEventPayload, HwalSegment};
use huma_core::packfile::{PackClass, PackObjectKind, PackObjectLoc};
use huma_core::wal::{apply_hwal_segment_with_cas, drain_outbox_to_hwal};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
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

/// Maximum number of `.hpak` packfiles (or loose objects) fetched per committed pull wave
/// so cold pulls stream into SQLite within seconds while keeping peak RAM bounded.
pub const DEFAULT_PULL_PACKFILE_WAVE_COUNT: usize = 32;

/// Soft aggregate byte cap (32 MiB) for a single wave-checkpointed pull batch.
pub const DEFAULT_PULL_PACKFILE_WAVE_BYTES: u64 = 32 * 1024 * 1024;

/// Maximum number of `.hwal` files fetched in a single `ObjectStore::get_many` call during pull.
pub const DEFAULT_PULL_WAL_BATCH_COUNT: usize = 256;

/// Soft event cap per committed pull wave so even metadata-only pulls checkpoint incrementally.
const DEFAULT_PULL_WAVE_MAX_EVENTS: usize = 1024;

/// Packfile size threshold (16 MiB) below which remote non-local `Mirror` `.hpak` files are
/// batch-fetched whole via `ObjectStore::get_many` rather than chunk-by-chunk `get_range`.
const MIRROR_BATCH_PACKFILE_MAX_BYTES: u64 = 16 * 1024 * 1024;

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

/// Live download/apply progress snapshot emitted wave-by-wave during
/// [`ModeASyncEngine::pull_and_apply_with_progress`].
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PullProgress {
    /// Current pull stage: `"listing"`, `"downloading-wal"`, `"downloading-packs"`, or `"applying"`.
    pub stage: String,
    pub completed_waves: usize,
    pub total_waves: usize,
    pub completed_objects: usize,
    pub total_objects: usize,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub pulled_events: usize,
    pub pulled_sessions: usize,
    pub pulled_turns: usize,
    pub remote_devices: usize,
}

/// Optional live progress listener invoked during
/// [`ModeASyncEngine::pull_and_apply_with_progress`].
pub type PullProgressCallback = Arc<dyn Fn(PullProgress) + Send + Sync>;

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

    /// Loads `sync_cursors` from `db`, discovers remote epochs and unapplied per-writer WALs,
    /// partitions work into bounded waves, and for each wave:
    /// 1. Downloads only that wave's missing packfiles/chunks via `ObjectStore::get_many`,
    ///    streaming directly into `LocalCasStore` and dropping raw buffers immediately;
    /// 2. Replays that wave's events into SQLite (`V2Database`) and atomically advances
    ///    `sync_cursors` so sessions appear live wave-by-wave and interrupted pulls resume cleanly;
    /// 3. Emits monotonic [`PullProgress`] updates when `on_progress` is provided.
    pub async fn pull_and_apply_with_progress(
        &self,
        db: &V2Database,
        cas: &LocalCasStore,
        clock: &HlcClock,
        remote_name: &str,
        hydration_mode: HydrationMode,
        on_progress: Option<PullProgressCallback>,
    ) -> StorageResult<PullReport> {
        let emit_progress = |progress: PullProgress| {
            if let Some(ref cb) = on_progress {
                cb(progress);
            }
        };

        emit_progress(PullProgress {
            stage: "listing".to_string(),
            ..PullProgress::default()
        });

        let cursors = load_cursor_set(db, remote_name)?;
        let discovery = self.catalog.discover_pull_work(&cursors).await?;

        let mut report = PullReport {
            hydration_mode,
            ..PullReport::default()
        };

        if discovery.latest_epoch.is_none() && discovery.pending_wals.is_empty() {
            return Ok(report);
        }

        let remote_devices = discovery.remote_devices;
        let mut completed_objects: usize = usize::from(discovery.latest_epoch.is_some());
        let mut downloaded_bytes: u64 = discovery
            .latest_epoch
            .as_ref()
            .map(|(_, _, sz)| *sz)
            .unwrap_or(0);

        // Fetch unapplied `.hwal` segments in bounded batches (single `get_many` for <= 256 WALs).
        let mut fetched_wals: Vec<PulledWalSegment> =
            Vec::with_capacity(discovery.pending_wals.len());
        let mut max_reported_total_objects = completed_objects;
        let mut max_reported_total_bytes = downloaded_bytes;
        if !discovery.pending_wals.is_empty() {
            let wal_est_bytes: u64 = discovery.pending_wals.iter().map(|w| w.size_bytes).sum();
            let mut wal_total_objects = completed_objects.saturating_add(discovery.pending_wals.len());
            let mut wal_total_bytes = downloaded_bytes.saturating_add(wal_est_bytes);

            emit_progress(PullProgress {
                stage: "downloading-wal".to_string(),
                completed_waves: 0,
                total_waves: 0,
                completed_objects,
                total_objects: wal_total_objects,
                downloaded_bytes,
                total_bytes: wal_total_bytes,
                pulled_events: 0,
                pulled_sessions: 0,
                pulled_turns: 0,
                remote_devices,
            });

            let wal_chunks: Vec<&[crate::mode_a::catalog::PendingWalSpec]> = discovery
                .pending_wals
                .chunks(DEFAULT_PULL_WAL_BATCH_COUNT)
                .collect();
            let num_wal_chunks = wal_chunks.len();
            for (chunk_idx, wal_chunk) in wal_chunks.into_iter().enumerate() {
                let (mut batch_wals, batch_wire_bytes) =
                    self.catalog.fetch_wal_segments(wal_chunk).await?;
                completed_objects = completed_objects.saturating_add(batch_wals.len());
                downloaded_bytes = downloaded_bytes.saturating_add(batch_wire_bytes);
                wal_total_objects = wal_total_objects.max(completed_objects);
                wal_total_bytes = wal_total_bytes.max(downloaded_bytes);
                fetched_wals.append(&mut batch_wals);

                if chunk_idx + 1 < num_wal_chunks {
                    emit_progress(PullProgress {
                        stage: "downloading-wal".to_string(),
                        completed_waves: 0,
                        total_waves: 0,
                        completed_objects,
                        total_objects: wal_total_objects,
                        downloaded_bytes,
                        total_bytes: wal_total_bytes,
                        pulled_events: 0,
                        pulled_sessions: 0,
                        pulled_turns: 0,
                        remote_devices,
                    });
                }
            }
            max_reported_total_objects = wal_total_objects;
            max_reported_total_bytes = wal_total_bytes;
        }

        // Build normalized global `PackObjectLoc` lookup map in deterministic HLC order so newer
        // WALs / compacted epochs win cleanly over older locators.
        let mut pulled_loc_map: HashMap<(String, String), PackObjectLoc> = HashMap::new();
        let mut epoch_defined_projects: HashSet<ProjectId> = HashSet::new();
        let mut epoch_defined_sessions: HashSet<SessionId> = HashSet::new();
        if let Some((_, ref epoch_doc, _)) = discovery.latest_epoch {
            for loc in &epoch_doc.object_locations {
                let mut norm = loc.clone();
                let kind = normalize_loc_kind(&norm.object_kind).to_string();
                norm.object_kind = kind.clone();
                pulled_loc_map.insert((kind, norm.object_hash.clone()), norm);
            }
            for ev in &epoch_doc.events {
                match &ev.payload {
                    HwalEventPayload::ProjectUpsert { project_id, .. } => {
                        epoch_defined_projects.insert(project_id.clone());
                    }
                    HwalEventPayload::SessionUpsert { session_id, .. } => {
                        epoch_defined_sessions.insert(*session_id);
                    }
                    _ => {}
                }
            }
        }

        // Sort a view of WAL references by `(hlc_max, writer_id, filename)` strictly for `pulled_loc_map`
        // precedence, then order the actual WALs preserving strict monotonic per-writer filename
        // order and cross-writer FK safety.
        {
            let mut loc_order: Vec<usize> = (0..fetched_wals.len()).collect();
            loc_order.sort_by(|&a, &b| {
                fetched_wals[a]
                    .segment
                    .hlc_max
                    .cmp(&fetched_wals[b].segment.hlc_max)
                    .then_with(|| {
                        fetched_wals[a]
                            .writer_device_id
                            .cmp(&fetched_wals[b].writer_device_id)
                    })
                    .then_with(|| fetched_wals[a].filename.cmp(&fetched_wals[b].filename))
            });
            for idx in loc_order {
                for loc in &fetched_wals[idx].segment.object_locations {
                    let mut norm = loc.clone();
                    let kind = normalize_loc_kind(&norm.object_kind).to_string();
                    norm.object_kind = kind.clone();
                    pulled_loc_map.insert((kind, norm.object_hash.clone()), norm);
                }
            }
        }

        let ordered_wals = order_wals_fk_safe(
            db,
            &epoch_defined_projects,
            &epoch_defined_sessions,
            fetched_wals,
        )?;

        let mut seen_event_ids: HashSet<Uuid> = HashSet::new();
        let mut planner = PullWavePlanner::new(
            db,
            cas,
            remote_name,
            hydration_mode,
            &pulled_loc_map,
            DEFAULT_PULL_PACKFILE_WAVE_COUNT,
            DEFAULT_PULL_PACKFILE_WAVE_BYTES,
        );

        let mut waves: Vec<PullWave> = Vec::new();
        if let Some((ep_meta, epoch_doc, _)) = discovery.latest_epoch {
            planner.plan_epoch_waves(
                ep_meta.filename,
                epoch_doc,
                &mut seen_event_ids,
                &mut waves,
            )?;
        }
        if !ordered_wals.is_empty() {
            planner.plan_wal_waves(ordered_wals, &mut seen_event_ids, &mut waves)?;
        }

        let total_waves = waves.len();
        let planned_pack_objects: usize = waves.iter().map(|w| w.planned_download_objects).sum();
        let planned_pack_bytes: u64 = waves.iter().map(|w| w.planned_download_bytes).sum();
        let mut total_objects = completed_objects
            .saturating_add(planned_pack_objects)
            .max(max_reported_total_objects);
        let mut total_bytes = downloaded_bytes
            .saturating_add(planned_pack_bytes)
            .max(max_reported_total_bytes);

        let mut pulled_session_ids: HashSet<SessionId> = HashSet::new();
        let mut fetched_text_packfiles: HashSet<String> = HashSet::new();

        for (wave_idx, wave) in waves.into_iter().enumerate() {
            let planned_wave_objects = wave.planned_download_objects;

            if planned_wave_objects > 0 {
                emit_progress(PullProgress {
                    stage: "downloading-packs".to_string(),
                    completed_waves: wave_idx,
                    total_waves,
                    completed_objects,
                    total_objects,
                    downloaded_bytes,
                    total_bytes,
                    pulled_events: report.events_pulled,
                    pulled_sessions: pulled_session_ids.len(),
                    pulled_turns: report.turns_indexed,
                    remote_devices,
                });
            }

            let mut downloaded_pack_records: Vec<(String, u64)> = Vec::new();
            let mut downloaded_chunk_records: Vec<(ContentHash, u64, u64)> = Vec::new();
            let mut wave_fetched_objects = 0usize;
            let mut wave_fetched_bytes = 0u64;

            // 1. Download this wave's missing solid `Text` `.hpak` packfiles and stream each
            //    unpacked `.hpack` / `TurnBlob` straight into `LocalCasStore`, dropping raw
            //    packfile buffers immediately.
            let text_keys_for_wave: Vec<(String, u64)> = wave
                .text_packfiles
                .into_iter()
                .filter(|(k, _)| !fetched_text_packfiles.contains(k))
                .collect();
            if !text_keys_for_wave.is_empty() {
                let sub_waves = partition_packfile_waves(
                    text_keys_for_wave,
                    DEFAULT_PULL_PACKFILE_WAVE_COUNT,
                    DEFAULT_PULL_PACKFILE_WAVE_BYTES,
                );
                for sub_wave_keys in sub_waves {
                    self.catalog
                        .fetch_and_stream_text_packfiles(
                            &sub_wave_keys,
                            |pf_key, entries, wire_bytes| {
                                fetched_text_packfiles.insert(pf_key);
                                wave_fetched_objects += 1;
                                wave_fetched_bytes = wave_fetched_bytes.saturating_add(wire_bytes);
                                for entry in entries {
                                    match entry.kind {
                                        PackObjectKind::Pack => {
                                            if !cas.has_pack(&entry.hash) {
                                                let receipt =
                                                    cas.put_pack_wire(&entry.hash, &entry.bytes)?;
                                                downloaded_pack_records
                                                    .push((entry.hash, receipt.wire_bytes));
                                                report.packs_downloaded += 1;
                                            }
                                        }
                                        PackObjectKind::TurnBlob | PackObjectKind::Chunk => {
                                            if !cas.has_chunk(&entry.hash) {
                                                let rec =
                                                    cas.put_chunk_wire(&entry.hash, &entry.bytes)?;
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
                                Ok(())
                            },
                        )
                        .await?;
                }
            }

            // Legacy loose fallback for any `.hpack` or `TurnBlob` referenced by this wave that
            // was not delivered by a `Text` `.hpak`.
            let mut loose_packs: Vec<String> = wave
                .loose_packs
                .into_iter()
                .filter(|h| !cas.has_pack(h))
                .collect();
            for pack_hash in &wave.all_packs {
                let hs = pack_hash.to_string();
                if !cas.has_pack(&hs) && !loose_packs.contains(&hs) {
                    loose_packs.push(hs);
                }
            }

            let mirror_turn_blobs: Vec<PackObjectLoc> = wave
                .mirror_turn_blobs
                .into_iter()
                .filter(|loc| !cas.has_chunk(&loc.object_hash))
                .collect();

            let mut loose_turn_blobs: Vec<String> = wave
                .loose_turn_blobs
                .into_iter()
                .filter(|h| !cas.has_chunk(h))
                .collect();
            for chunk_hash in &wave.all_turn_blob_chunks {
                let hs = chunk_hash.to_string();
                if !cas.has_chunk(&hs)
                    && !loose_turn_blobs.contains(&hs)
                    && !mirror_turn_blobs.iter().any(|l| l.object_hash == hs)
                {
                    loose_turn_blobs.push(hs);
                }
            }

            if !loose_packs.is_empty() {
                for sub_wave in loose_packs.chunks(DEFAULT_PULL_PACKFILE_WAVE_COUNT) {
                    self.catalog
                        .fetch_and_stream_packs(sub_wave, |pack_hash, wire, remote_bytes| {
                            wave_fetched_objects += 1;
                            wave_fetched_bytes = wave_fetched_bytes.saturating_add(remote_bytes);
                            if !cas.has_pack(&pack_hash) {
                                let receipt = cas.put_pack_wire(&pack_hash, &wire)?;
                                downloaded_pack_records.push((pack_hash, receipt.wire_bytes));
                                report.packs_downloaded += 1;
                            }
                            Ok(())
                        })
                        .await?;
                }
            }

            if !loose_turn_blobs.is_empty() {
                for sub_wave in loose_turn_blobs.chunks(DEFAULT_PULL_PACKFILE_WAVE_COUNT) {
                    self.catalog
                        .fetch_and_stream_chunks(sub_wave, |chunk_hash, wire, remote_bytes| {
                            wave_fetched_objects += 1;
                            wave_fetched_bytes = wave_fetched_bytes.saturating_add(remote_bytes);
                            if !cas.has_chunk(&chunk_hash) {
                                let rec = cas.put_chunk_wire(&chunk_hash, &wire)?;
                                downloaded_chunk_records.push((
                                    rec.chunk_hash,
                                    rec.raw_bytes,
                                    rec.wire_bytes,
                                ));
                                report.chunks_downloaded += 1;
                            }
                            Ok(())
                        })
                        .await?;
                }
            }

            if !mirror_turn_blobs.is_empty() {
                let fetched: Vec<(String, Vec<u8>, u64)> = stream::iter(mirror_turn_blobs)
                    .map(|loc| async move {
                        let range_bytes = u64::from(loc.length);
                        let wire = self
                            .catalog
                            .fetch_mirror_chunk_range(
                                &loc.packfile_key,
                                loc.offset,
                                loc.length,
                                &loc.object_hash,
                            )
                            .await?;
                        Ok::<(String, Vec<u8>, u64), StorageError>((
                            loc.object_hash,
                            wire,
                            range_bytes,
                        ))
                    })
                    .buffer_unordered(self.catalog.effective_download_concurrency())
                    .try_collect()
                    .await?;
                for (chunk_hash, wire, range_bytes) in fetched {
                    wave_fetched_objects += 1;
                    wave_fetched_bytes = wave_fetched_bytes.saturating_add(range_bytes);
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

            // 2. In Eager mode, immediately download this wave's remaining missing chunks
            //    (grouped by Mirror `.hpak` or falling back to legacy loose chunks). In OnDemand
            //    mode (default, ADR-6), perform ZERO downloads of Mirror `.hpak` files!
            if hydration_mode == HydrationMode::Eager {
                let eager_text_keys: Vec<(String, u64)> = wave
                    .eager_text_packfiles
                    .into_iter()
                    .filter(|(k, _)| !fetched_text_packfiles.contains(k))
                    .collect();
                if !eager_text_keys.is_empty() {
                    let sub_waves = partition_packfile_waves(
                        eager_text_keys,
                        DEFAULT_PULL_PACKFILE_WAVE_COUNT,
                        DEFAULT_PULL_PACKFILE_WAVE_BYTES,
                    );
                    for sub_wave_keys in sub_waves {
                        self.catalog
                            .fetch_and_stream_text_packfiles(
                                &sub_wave_keys,
                                |pf_key, entries, wire_bytes| {
                                    fetched_text_packfiles.insert(pf_key);
                                    wave_fetched_objects += 1;
                                    wave_fetched_bytes =
                                        wave_fetched_bytes.saturating_add(wire_bytes);
                                    for entry in entries {
                                        if matches!(
                                            entry.kind,
                                            PackObjectKind::Chunk | PackObjectKind::TurnBlob
                                        ) && !cas.has_chunk(&entry.hash)
                                        {
                                            let rec =
                                                cas.put_chunk_wire(&entry.hash, &entry.bytes)?;
                                            downloaded_chunk_records.push((
                                                rec.chunk_hash,
                                                rec.raw_bytes,
                                                rec.wire_bytes,
                                            ));
                                            report.chunks_downloaded += 1;
                                        }
                                    }
                                    Ok(())
                                },
                            )
                            .await?;
                    }
                }

                if !wave.eager_mirror_groups.is_empty() {
                    let mut single_chunk_locs: Vec<PackObjectLoc> = Vec::new();
                    let mut multi_chunk_groups: Vec<(String, Vec<PackObjectLoc>)> = Vec::new();
                    for (pf_key, locs) in wave.eager_mirror_groups {
                        let still_missing: Vec<PackObjectLoc> = locs
                            .into_iter()
                            .filter(|l| !cas.has_chunk(&l.object_hash))
                            .collect();
                        if still_missing.len() == 1
                            && self.catalog.store().kind() != RemoteKind::Rclone
                        {
                            single_chunk_locs.extend(still_missing);
                        } else if !still_missing.is_empty() {
                            multi_chunk_groups.push((pf_key, still_missing));
                        }
                    }

                    if !single_chunk_locs.is_empty() {
                        let fetched_ranges: Vec<(String, Vec<u8>, u64)> =
                            stream::iter(single_chunk_locs)
                                .map(|loc| async move {
                                    let range_bytes = u64::from(loc.length);
                                    let wire = self
                                        .catalog
                                        .fetch_mirror_chunk_range(
                                            &loc.packfile_key,
                                            loc.offset,
                                            loc.length,
                                            &loc.object_hash,
                                        )
                                        .await?;
                                    Ok::<(String, Vec<u8>, u64), StorageError>((
                                        loc.object_hash,
                                        wire,
                                        range_bytes,
                                    ))
                                })
                                .buffer_unordered(self.catalog.effective_download_concurrency())
                                .try_collect()
                                .await?;

                        for (chunk_hash, wire, range_bytes) in fetched_ranges {
                            wave_fetched_objects += 1;
                            wave_fetched_bytes = wave_fetched_bytes.saturating_add(range_bytes);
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
                        for sub_wave in mirror_waves {
                            let group_count = sub_wave.len();
                            let mirror_bytes = self
                                .catalog
                                .fetch_and_stream_mirror_packfiles_chunks(
                                    &sub_wave,
                                    |chunk_hash, wire| {
                                        if !cas.has_chunk(&chunk_hash) {
                                            let rec = cas.put_chunk_wire(&chunk_hash, &wire)?;
                                            downloaded_chunk_records.push((
                                                rec.chunk_hash,
                                                rec.raw_bytes,
                                                rec.wire_bytes,
                                            ));
                                            report.chunks_downloaded += 1;
                                        }
                                        Ok(())
                                    },
                                )
                                .await?;
                            wave_fetched_objects += group_count;
                            wave_fetched_bytes = wave_fetched_bytes.saturating_add(mirror_bytes);
                        }
                    }
                }

                let mut eager_loose_chunks: Vec<String> = wave
                    .eager_loose_chunks
                    .into_iter()
                    .filter(|h| !cas.has_chunk(h))
                    .collect();
                for chunk_hash in &wave.all_chunks {
                    let hs = chunk_hash.to_string();
                    if !cas.has_chunk(&hs) && !eager_loose_chunks.contains(&hs) {
                        eager_loose_chunks.push(hs);
                    }
                }

                if !eager_loose_chunks.is_empty() {
                    for sub_wave in eager_loose_chunks.chunks(DEFAULT_PULL_PACKFILE_WAVE_COUNT) {
                        self.catalog
                            .fetch_and_stream_chunks(sub_wave, |chunk_hash, wire, remote_bytes| {
                                wave_fetched_objects += 1;
                                wave_fetched_bytes =
                                    wave_fetched_bytes.saturating_add(remote_bytes);
                                if !cas.has_chunk(&chunk_hash) {
                                    let rec = cas.put_chunk_wire(&chunk_hash, &wire)?;
                                    downloaded_chunk_records.push((
                                        rec.chunk_hash,
                                        rec.raw_bytes,
                                        rec.wire_bytes,
                                    ));
                                    report.chunks_downloaded += 1;
                                }
                                Ok(())
                            })
                            .await?;
                    }
                }
            }

            completed_objects =
                completed_objects.saturating_add(planned_wave_objects.max(wave_fetched_objects));
            total_objects = total_objects.max(completed_objects);
            downloaded_bytes = downloaded_bytes.saturating_add(wave_fetched_bytes);
            total_bytes = total_bytes.max(downloaded_bytes);

            // 3. Emit `stage = "applying"` before replaying this wave's events into SQLite.
            emit_progress(PullProgress {
                stage: "applying".to_string(),
                completed_waves: wave_idx,
                total_waves,
                completed_objects,
                total_objects,
                downloaded_bytes,
                total_bytes,
                pulled_events: report.events_pulled,
                pulled_sessions: pulled_session_ids.len(),
                pulled_turns: report.turns_indexed,
                remote_devices,
            });

            // 4. Replay this wave's events in deterministic FK-safe HLC order while preserving
            //    exact `writer_device_id` attribution on every HeadAdvance.
            let mut wave_events = wave.events;
            wave_events.sort_by(|a, b| {
                a.event
                    .hlc
                    .cmp(&b.event.hlc)
                    .then_with(|| a.event.event_id.cmp(&b.event.event_id))
            });
            let wave_event_count = wave_events.len();
            let mut wave_session_ids: HashSet<SessionId> = HashSet::new();
            for item in &wave_events {
                match &item.event.payload {
                    HwalEventPayload::SessionUpsert { session_id, .. }
                    | HwalEventPayload::HeadAdvance { session_id, .. }
                    | HwalEventPayload::TagDelta { session_id, .. } => {
                        wave_session_ids.insert(*session_id);
                    }
                    HwalEventPayload::ProjectUpsert { .. } => {}
                }
            }

            if !wave_events.is_empty() {
                let segments = build_replay_segments(wave_events)?;
                for seg in &segments {
                    let apply_rep = apply_hwal_segment_with_cas(db, seg, clock, Some(cas))?;
                    report.turns_indexed += apply_rep.turns_indexed_from_packs;
                    report.snapshots_indexed += apply_rep.snapshots_indexed_from_packs;
                    report.heads_advanced += apply_rep.heads_advanced;
                    report.drift_warnings.extend(apply_rep.drift_warnings);
                }
            }

            // 5. Atomically persist this wave's PackObjectLocs, downloaded chunk/pack metadata,
            //    and updated `sync_cursors` so waves 1..K-1 remain durably checkpointed even if
            //    wave K fails!
            let now_iso = Utc::now().to_rfc3339();
            db.with_immediate_tx(|tx| {
                for loc in &wave.object_locations {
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

                for (pack_hash, wire_bytes) in &downloaded_pack_records {
                    tx.upsert_remote_object(&RemoteObjectRecord::standalone(
                        remote_name,
                        "pack",
                        pack_hash.clone(),
                        *wire_bytes,
                        now_iso.clone(),
                    ))?;
                }
                for pack_hash in &wave.all_packs {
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
                for chunk_hash in &wave.all_chunks {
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

                if let Some(ref ep) = wave.commit_epoch_cursor {
                    tx.upsert_sync_cursor(&SyncCursorRecord {
                        remote_name: remote_name.to_string(),
                        scope_type: "epoch".to_string(),
                        scope_key: "latest".to_string(),
                        cursor_value: ep.clone(),
                        updated_at: now_iso.clone(),
                    })?;
                }
                for (writer, wal_name) in &wave.commit_writer_cursors {
                    let prev = tx.get_sync_cursor(remote_name, "writer_wal", writer)?;
                    if prev.as_ref().is_none_or(|c| wal_name > &c.cursor_value) {
                        tx.upsert_sync_cursor(&SyncCursorRecord {
                            remote_name: remote_name.to_string(),
                            scope_type: "writer_wal".to_string(),
                            scope_key: writer.clone(),
                            cursor_value: wal_name.clone(),
                            updated_at: now_iso.clone(),
                        })?;
                    }
                }

                Ok(())
            })?;

            report.events_pulled += wave_event_count;
            pulled_session_ids.extend(wave_session_ids);

            emit_progress(PullProgress {
                stage: "applying".to_string(),
                completed_waves: wave_idx + 1,
                total_waves,
                completed_objects,
                total_objects,
                downloaded_bytes,
                total_bytes,
                pulled_events: report.events_pulled,
                pulled_sessions: pulled_session_ids.len(),
                pulled_turns: report.turns_indexed,
                remote_devices,
            });
        }

        Ok(report)
    }

    /// Loads `sync_cursors` from `db`, pulls delta events from the remote in bounded checkpointed
    /// waves, fetches missing text Turn `.hpack`s (for instant local FTS5 search), optionally
    /// fetches mirror chunks in [`HydrationMode::Eager`], replays idempotently via
    /// `apply_hwal_segment_with_cas`, and persists updated cursors.
    pub async fn pull_and_apply(
        &self,
        db: &V2Database,
        cas: &LocalCasStore,
        clock: &HlcClock,
        remote_name: &str,
        hydration_mode: HydrationMode,
    ) -> StorageResult<PullReport> {
        self.pull_and_apply_with_progress(db, cas, clock, remote_name, hydration_mode, None)
            .await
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
    /// snapshot — batching whole `Mirror` `.hpak` packfiles via `ObjectStore::get_many` for
    /// subprocess/high-latency stores (e.g. `rclone`) or multi-chunk / high-coverage packfiles,
    /// falling back to `ObjectStore::get_range` for local stores or single tiny chunks in huge
    /// S3/R2 packfiles, single-GET cached unpack for `Text` packfiles, and seamless legacy
    /// fallback for loose `v2/objects/chunks/` blobs — verifies SHA-256 integrity, persists
    /// unpacked chunks incrementally to `LocalCasStore` and SQLite as each packfile/wave
    /// completes, and marks `local_chunks.cached_locally = 1` and
    /// `session_heads.native_mirror_hydrated = 1`.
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
        let mut chunks_fetched = 0usize;
        if !missing.is_empty() {
            let mut text_packfile_targets: BTreeMap<String, (u64, HashSet<String>)> =
                BTreeMap::new();
            let mut mirror_groups: BTreeMap<String, Vec<PackObjectLoc>> = BTreeMap::new();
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
                            let pack_class = rec.pack_class.unwrap_or(PackClass::Mirror);
                            mirror_groups
                                .entry(key.clone())
                                .or_default()
                                .push(PackObjectLoc {
                                    object_kind: "chunk".to_string(),
                                    object_hash: hash_str,
                                    packfile_key: key,
                                    offset: off,
                                    length: len,
                                    pack_class,
                                    wire_bytes: rec.wire_bytes,
                                });
                        }
                        continue;
                    }
                }
                loose_targets.push(hash_str);
            }

            // 1. Fetch each distinct `Text` `.hpak` ONCE per call in bounded batch waves via
            //    `ObjectStore::get_many`, persisting each wave incrementally to CAS + SQLite.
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
                    let mut wave_persisted: Vec<(ContentHash, u64, u64)> = Vec::new();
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
                                bytes_fetched = bytes_fetched.saturating_add(rec.wire_bytes);
                                chunks_fetched += 1;
                                wave_persisted.push((
                                    rec.chunk_hash,
                                    rec.raw_bytes,
                                    rec.wire_bytes,
                                ));
                            }
                        }
                    }
                    persist_hydrated_chunks_tx(db, remote_name, &wave_persisted)?;
                }
            }

            // 2. Hydrate `Mirror` packfile chunks grouped by `packfile_key`:
            //    - `RemoteKind::Rclone`: always batch whole `.hpak`s via `ObjectStore::get_many`
            //      (1 single `rclone copy --files-from-raw` subprocess instead of N cold
            //      `rclone cat --offset` subprocesses!).
            //    - Remote HTTP stores (`S3`, `CfR2`, `Oss`, `WebDav`, `GDrive`, etc.): batch whole
            //      `.hpak`s whenever >= 2 chunks are needed, needed bytes >= 25% of pack, or pack
            //      size <= 16 MiB; fall back to `get_range` only for a single small chunk in a
            //      large packfile.
            //    - `RemoteKind::Local`: native zero-overhead `get_range` (no subprocess or RTT).
            if !mirror_groups.is_empty() {
                let store_kind = self.catalog.store().kind();
                let mut batch_groups: Vec<(MirrorPackfileFetchGroup, u64)> = Vec::new();
                let mut range_targets: Vec<PackObjectLoc> = Vec::new();

                for (pf_key, locs) in mirror_groups {
                    let needed_bytes: u64 = locs.iter().map(|l| u64::from(l.length)).sum();
                    let pack_objs = db.list_remote_objects_in_packfile(remote_name, &pf_key)?;
                    let est_pack_bytes = pack_objs
                        .iter()
                        .filter_map(|r| {
                            Some(r.pack_offset?.saturating_add(u64::from(r.pack_length?)))
                        })
                        .max()
                        .unwrap_or_else(|| {
                            locs.iter()
                                .map(|l| l.offset.saturating_add(u64::from(l.length)))
                                .max()
                                .unwrap_or(0)
                        });

                    let use_batch_packfile = should_batch_fetch_mirror_packfile(
                        store_kind,
                        locs.len(),
                        needed_bytes,
                        est_pack_bytes,
                    );

                    if use_batch_packfile {
                        let required_hashes: HashSet<&str> =
                            locs.iter().map(|l| l.object_hash.as_str()).collect();
                        let mut sibling_locs: Vec<PackObjectLoc> = Vec::new();
                        for rec in pack_objs {
                            if rec.object_kind != "chunk"
                                || rec.pack_class != Some(PackClass::Mirror)
                                || required_hashes.contains(rec.object_hash.as_str())
                                || cas.has_chunk(&rec.object_hash)
                            {
                                continue;
                            }
                            if let (Some(off), Some(len)) = (rec.pack_offset, rec.pack_length) {
                                sibling_locs.push(PackObjectLoc {
                                    object_kind: "chunk".to_string(),
                                    object_hash: rec.object_hash,
                                    packfile_key: pf_key.clone(),
                                    offset: off,
                                    length: len,
                                    pack_class: PackClass::Mirror,
                                    wire_bytes: rec.wire_bytes,
                                });
                            }
                        }
                        batch_groups.push((
                            MirrorPackfileFetchGroup {
                                packfile_key: pf_key,
                                required_locs: locs,
                                sibling_locs,
                            },
                            est_pack_bytes,
                        ));
                    } else {
                        range_targets.extend(locs);
                    }
                }

                if !batch_groups.is_empty() {
                    let mirror_waves = partition_mirror_fetch_waves(
                        batch_groups,
                        DEFAULT_PULL_PACKFILE_WAVE_COUNT,
                        DEFAULT_PULL_PACKFILE_WAVE_BYTES,
                    );
                    for wave in mirror_waves {
                        self.catalog
                            .fetch_and_stream_mirror_packfiles_with_siblings(
                                &wave,
                                |_pf_key, req_chunks, sib_chunks, _wire_bytes| {
                                    let mut pack_persisted: Vec<(ContentHash, u64, u64)> =
                                        Vec::with_capacity(req_chunks.len() + sib_chunks.len());
                                    for (chunk_hash_str, wire_bytes) in req_chunks {
                                        if !cas.has_chunk(&chunk_hash_str) {
                                            let rec =
                                                cas.put_chunk_wire(&chunk_hash_str, &wire_bytes)?;
                                            bytes_fetched =
                                                bytes_fetched.saturating_add(rec.wire_bytes);
                                            chunks_fetched += 1;
                                            pack_persisted.push((
                                                rec.chunk_hash,
                                                rec.raw_bytes,
                                                rec.wire_bytes,
                                            ));
                                        }
                                    }
                                    for (chunk_hash_str, wire_bytes) in sib_chunks {
                                        if !cas.has_chunk(&chunk_hash_str) {
                                            if let Ok(rec) =
                                                cas.put_chunk_wire(&chunk_hash_str, &wire_bytes)
                                            {
                                                pack_persisted.push((
                                                    rec.chunk_hash,
                                                    rec.raw_bytes,
                                                    rec.wire_bytes,
                                                ));
                                            }
                                        }
                                    }
                                    // Persist every unpacked packfile immediately so a timeout on
                                    // a subsequent packfile/wave never discards completed work.
                                    persist_hydrated_chunks_tx(db, remote_name, &pack_persisted)?;
                                    Ok(())
                                },
                            )
                            .await?;
                    }
                }

                if !range_targets.is_empty() {
                    // Persist each completed range chunk incrementally instead of buffering the
                    // entire stream in `.try_collect()` before writing anything to CAS/SQLite.
                    let mut range_stream = stream::iter(range_targets)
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
                        .buffer_unordered(self.catalog.effective_download_concurrency());

                    let mut range_persisted: Vec<(ContentHash, u64, u64)> = Vec::new();
                    let mut first_err: Option<StorageError> = None;
                    while let Some(item) = range_stream.next().await {
                        match item {
                            Ok((chunk_hash_str, wire_bytes)) => {
                                if !cas.has_chunk(&chunk_hash_str) {
                                    let rec = cas.put_chunk_wire(&chunk_hash_str, &wire_bytes)?;
                                    bytes_fetched = bytes_fetched.saturating_add(rec.wire_bytes);
                                    chunks_fetched += 1;
                                    range_persisted.push((
                                        rec.chunk_hash,
                                        rec.raw_bytes,
                                        rec.wire_bytes,
                                    ));
                                }
                            }
                            Err(err) => {
                                if first_err.is_none() {
                                    first_err = Some(err);
                                }
                                break;
                            }
                        }
                    }
                    persist_hydrated_chunks_tx(db, remote_name, &range_persisted)?;
                    if let Some(err) = first_err {
                        return Err(err);
                    }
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
                    let mut wave_persisted: Vec<(ContentHash, u64, u64)> =
                        Vec::with_capacity(fetched.len());
                    for (chunk_hash_str, wire_bytes) in fetched {
                        if !cas.has_chunk(&chunk_hash_str) {
                            let rec = cas.put_chunk_wire(&chunk_hash_str, &wire_bytes)?;
                            bytes_fetched = bytes_fetched.saturating_add(rec.wire_bytes);
                            chunks_fetched += 1;
                            wave_persisted.push((rec.chunk_hash, rec.raw_bytes, rec.wire_bytes));
                        }
                    }
                    persist_hydrated_chunks_tx(db, remote_name, &wave_persisted)?;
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

        db.with_immediate_tx(|tx| {
            tx.upsert_head(&head)?;
            Ok(())
        })?;

        Ok(HydrateHeadReport {
            session_id,
            head_id: head_id.clone(),
            chunks_fetched,
            chunks_already_local,
            bytes_fetched,
            native_mirror_hydrated,
        })
    }

    /// Runs a clean bidirectional Mode A sync cycle (`pull_and_apply_with_progress` followed by
    /// `push_pending`) with separate optional progress listeners for pull and push phases.
    #[allow(clippy::too_many_arguments)]
    pub async fn sync_with_progress_and_pull(
        &self,
        db: &V2Database,
        cas: &LocalCasStore,
        clock: &HlcClock,
        remote_name: &str,
        hydration_mode: HydrationMode,
        push_opts: &PushOptions,
        on_pull_progress: Option<PullProgressCallback>,
        on_push_progress: Option<PushProgressCallback>,
    ) -> StorageResult<BidirectionalSyncReport> {
        let pull = self
            .pull_and_apply_with_progress(
                db,
                cas,
                clock,
                remote_name,
                hydration_mode,
                on_pull_progress,
            )
            .await?;
        let push = if let Some(cb) = on_push_progress {
            let mut effective_push_opts = push_opts.clone();
            effective_push_opts.on_progress = Some(cb);
            self.push_pending(db, cas, remote_name, &effective_push_opts)
                .await?
        } else {
            self.push_pending(db, cas, remote_name, push_opts).await?
        };
        Ok(BidirectionalSyncReport { pull, push })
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
        self.sync_with_progress_and_pull(
            db,
            cas,
            clock,
            remote_name,
            hydration_mode,
            push_opts,
            None,
            None,
        )
        .await
    }
}

#[derive(Default)]
struct PullWave {
    events: Vec<PulledEventWithWriter>,
    object_locations: Vec<PackObjectLoc>,
    all_packs: BTreeSet<ContentHash>,
    all_turn_blob_chunks: BTreeSet<ContentHash>,
    all_chunks: BTreeSet<ContentHash>,
    text_packfiles: BTreeMap<String, u64>,
    loose_packs: Vec<String>,
    loose_turn_blobs: Vec<String>,
    mirror_turn_blobs: Vec<PackObjectLoc>,
    eager_text_packfiles: BTreeMap<String, u64>,
    eager_mirror_groups: BTreeMap<String, Vec<PackObjectLoc>>,
    eager_loose_chunks: Vec<String>,
    planned_download_objects: usize,
    planned_download_bytes: u64,
    commit_epoch_cursor: Option<String>,
    commit_writer_cursors: BTreeMap<String, String>,
}

impl PullWave {
    fn is_empty(&self) -> bool {
        self.events.is_empty()
            && self.commit_epoch_cursor.is_none()
            && self.commit_writer_cursors.is_empty()
    }

    fn recompute_planned_totals(&mut self) {
        let text_bytes: u64 = self.text_packfiles.values().copied().sum();
        let mirror_tb_bytes: u64 = self
            .mirror_turn_blobs
            .iter()
            .map(|l| u64::from(l.length))
            .sum();
        let eager_text_bytes: u64 = self.eager_text_packfiles.values().copied().sum();
        let eager_mirror_bytes: u64 = self
            .eager_mirror_groups
            .values()
            .map(|locs| estimate_mirror_group_bytes(locs))
            .sum();

        self.planned_download_objects = self.text_packfiles.len()
            + self.loose_packs.len()
            + self.loose_turn_blobs.len()
            + self.mirror_turn_blobs.len()
            + self.eager_text_packfiles.len()
            + self.eager_mirror_groups.len()
            + self.eager_loose_chunks.len();
        self.planned_download_bytes = text_bytes
            .saturating_add(mirror_tb_bytes)
            .saturating_add(eager_text_bytes)
            .saturating_add(eager_mirror_bytes);
    }
}

#[derive(Default)]
struct UnitDownloadPlan {
    all_packs: BTreeSet<ContentHash>,
    all_turn_blob_chunks: BTreeSet<ContentHash>,
    all_chunks: BTreeSet<ContentHash>,
    missing_pack_hashes: Vec<String>,
    missing_chunk_hashes: Vec<String>,
    text_packfiles: BTreeMap<String, u64>,
    loose_packs: Vec<String>,
    loose_turn_blobs: Vec<String>,
    mirror_turn_blobs: Vec<PackObjectLoc>,
    eager_text_packfiles: BTreeMap<String, u64>,
    eager_mirror_groups: BTreeMap<String, Vec<PackObjectLoc>>,
    eager_loose_chunks: Vec<String>,
    marginal_objects: usize,
    marginal_bytes: u64,
}

fn estimate_mirror_group_bytes(locs: &[PackObjectLoc]) -> u64 {
    if locs.len() == 1 {
        u64::from(locs[0].length)
    } else {
        locs.iter()
            .map(|l| l.offset.saturating_add(u64::from(l.length)))
            .max()
            .unwrap_or(0)
    }
}

fn estimate_combined_mirror_group_bytes(
    existing: &[PackObjectLoc],
    added: &[PackObjectLoc],
) -> u64 {
    let total_len = existing.len() + added.len();
    if total_len == 1 {
        existing
            .first()
            .or_else(|| added.first())
            .map(|l| u64::from(l.length))
            .unwrap_or(0)
    } else {
        existing
            .iter()
            .chain(added.iter())
            .map(|l| l.offset.saturating_add(u64::from(l.length)))
            .max()
            .unwrap_or(0)
    }
}

struct PullWavePlanner<'a> {
    db: &'a V2Database,
    cas: &'a LocalCasStore,
    remote_name: &'a str,
    hydration_mode: HydrationMode,
    pulled_loc_map: &'a HashMap<(String, String), PackObjectLoc>,
    planned_text_packfiles: HashSet<String>,
    planned_packs: HashSet<String>,
    planned_chunks: HashSet<String>,
    max_wave_objects: usize,
    max_wave_bytes: u64,
}

impl<'a> PullWavePlanner<'a> {
    fn new(
        db: &'a V2Database,
        cas: &'a LocalCasStore,
        remote_name: &'a str,
        hydration_mode: HydrationMode,
        pulled_loc_map: &'a HashMap<(String, String), PackObjectLoc>,
        max_wave_objects: usize,
        max_wave_bytes: u64,
    ) -> Self {
        Self {
            db,
            cas,
            remote_name,
            hydration_mode,
            pulled_loc_map,
            planned_text_packfiles: HashSet::new(),
            planned_packs: HashSet::new(),
            planned_chunks: HashSet::new(),
            max_wave_objects: max_wave_objects.max(1),
            max_wave_bytes: max_wave_bytes.max(1),
        }
    }

    fn compute_unit_plan(
        &self,
        current_wave: &PullWave,
        events: &[PulledEventWithWriter],
    ) -> StorageResult<UnitDownloadPlan> {
        let mut plan = UnitDownloadPlan::default();
        for item in events {
            if let HwalEventPayload::HeadAdvance {
                pack_hash,
                required_chunks,
                turn_blob_chunks,
                ..
            } = &item.event.payload
            {
                plan.all_packs.insert(pack_hash.clone());
                plan.all_turn_blob_chunks
                    .extend(turn_blob_chunks.iter().cloned());
                plan.all_chunks.extend(required_chunks.iter().cloned());
                plan.all_chunks.extend(turn_blob_chunks.iter().cloned());
            }
        }

        let mut unit_seen_tb: HashSet<String> = HashSet::new();

        for pack_hash in &plan.all_packs {
            let hs = pack_hash.to_string();
            if self.cas.has_pack(&hs) || self.planned_packs.contains(&hs) {
                continue;
            }
            plan.missing_pack_hashes.push(hs.clone());
            match resolve_pack_loc(self.db, self.remote_name, self.pulled_loc_map, "pack", &hs)? {
                Some(loc) if loc.pack_class == PackClass::Text => {
                    if !self.planned_text_packfiles.contains(&loc.packfile_key)
                        && !plan.text_packfiles.contains_key(&loc.packfile_key)
                    {
                        let len = u64::from(loc.length);
                        plan.text_packfiles.insert(loc.packfile_key, len);
                        plan.marginal_objects += 1;
                        plan.marginal_bytes = plan.marginal_bytes.saturating_add(len);
                    }
                }
                _ => {
                    plan.loose_packs.push(hs);
                    plan.marginal_objects += 1;
                }
            }
        }

        for chunk_hash in &plan.all_turn_blob_chunks {
            let hs = chunk_hash.to_string();
            if self.cas.has_chunk(&hs) || self.planned_chunks.contains(&hs) {
                continue;
            }
            unit_seen_tb.insert(hs.clone());
            plan.missing_chunk_hashes.push(hs.clone());
            match resolve_pack_loc(
                self.db,
                self.remote_name,
                self.pulled_loc_map,
                "chunk",
                &hs,
            )? {
                Some(loc) if loc.pack_class == PackClass::Text => {
                    if !self.planned_text_packfiles.contains(&loc.packfile_key)
                        && !plan.text_packfiles.contains_key(&loc.packfile_key)
                    {
                        let len = u64::from(loc.length);
                        plan.text_packfiles.insert(loc.packfile_key, len);
                        plan.marginal_objects += 1;
                        plan.marginal_bytes = plan.marginal_bytes.saturating_add(len);
                    }
                }
                Some(loc) if loc.pack_class == PackClass::Mirror => {
                    let len = u64::from(loc.length);
                    plan.mirror_turn_blobs.push(loc);
                    plan.marginal_objects += 1;
                    plan.marginal_bytes = plan.marginal_bytes.saturating_add(len);
                }
                _ => {
                    plan.loose_turn_blobs.push(hs);
                    plan.marginal_objects += 1;
                }
            }
        }

        if self.hydration_mode == HydrationMode::Eager {
            for chunk_hash in &plan.all_chunks {
                let hs = chunk_hash.to_string();
                if self.cas.has_chunk(&hs)
                    || self.planned_chunks.contains(&hs)
                    || unit_seen_tb.contains(&hs)
                {
                    continue;
                }
                plan.missing_chunk_hashes.push(hs.clone());
                match resolve_pack_loc(
                    self.db,
                    self.remote_name,
                    self.pulled_loc_map,
                    "chunk",
                    &hs,
                )? {
                    Some(loc) if loc.pack_class == PackClass::Text => {
                        if !self.planned_text_packfiles.contains(&loc.packfile_key)
                            && !plan.text_packfiles.contains_key(&loc.packfile_key)
                            && !plan.eager_text_packfiles.contains_key(&loc.packfile_key)
                        {
                            let len = u64::from(loc.length);
                            plan.eager_text_packfiles.insert(loc.packfile_key, len);
                            plan.marginal_objects += 1;
                            plan.marginal_bytes = plan.marginal_bytes.saturating_add(len);
                        }
                    }
                    Some(loc) => {
                        plan.eager_mirror_groups
                            .entry(loc.packfile_key.clone())
                            .or_default()
                            .push(loc);
                    }
                    None => {
                        plan.eager_loose_chunks.push(hs);
                        plan.marginal_objects += 1;
                    }
                }
            }

            for (pf_key, locs) in &plan.eager_mirror_groups {
                if let Some(existing_locs) = current_wave.eager_mirror_groups.get(pf_key) {
                    let old_est = estimate_mirror_group_bytes(existing_locs);
                    let new_est = estimate_combined_mirror_group_bytes(existing_locs, locs);
                    plan.marginal_bytes = plan
                        .marginal_bytes
                        .saturating_add(new_est.saturating_sub(old_est));
                } else {
                    plan.marginal_objects += 1;
                    plan.marginal_bytes = plan
                        .marginal_bytes
                        .saturating_add(estimate_mirror_group_bytes(locs));
                }
            }
        }

        Ok(plan)
    }

    fn absorb_unit(
        &mut self,
        current_wave: &mut PullWave,
        plan: UnitDownloadPlan,
        events: Vec<PulledEventWithWriter>,
        object_locations: Vec<PackObjectLoc>,
        commit_epoch_cursor: Option<String>,
        commit_writer_cursors: BTreeMap<String, String>,
    ) {
        current_wave.events.extend(events);
        current_wave.object_locations.extend(object_locations);
        current_wave.all_packs.extend(plan.all_packs);
        current_wave
            .all_turn_blob_chunks
            .extend(plan.all_turn_blob_chunks);
        current_wave.all_chunks.extend(plan.all_chunks);

        for (pf_key, len) in plan.text_packfiles {
            self.planned_text_packfiles.insert(pf_key.clone());
            current_wave.text_packfiles.entry(pf_key).or_insert(len);
        }
        current_wave.loose_packs.extend(plan.loose_packs);
        current_wave.loose_turn_blobs.extend(plan.loose_turn_blobs);
        current_wave
            .mirror_turn_blobs
            .extend(plan.mirror_turn_blobs);
        for (pf_key, len) in plan.eager_text_packfiles {
            self.planned_text_packfiles.insert(pf_key.clone());
            current_wave
                .eager_text_packfiles
                .entry(pf_key)
                .or_insert(len);
        }
        for (pf_key, locs) in plan.eager_mirror_groups {
            current_wave
                .eager_mirror_groups
                .entry(pf_key)
                .or_default()
                .extend(locs);
        }
        current_wave
            .eager_loose_chunks
            .extend(plan.eager_loose_chunks);

        self.planned_packs.extend(plan.missing_pack_hashes);
        self.planned_chunks.extend(plan.missing_chunk_hashes);

        if commit_epoch_cursor.is_some() {
            current_wave.commit_epoch_cursor = commit_epoch_cursor;
        }
        for (writer, wal_name) in commit_writer_cursors {
            let entry = current_wave
                .commit_writer_cursors
                .entry(writer)
                .or_insert_with(|| wal_name.clone());
            if wal_name > *entry {
                *entry = wal_name;
            }
        }

        current_wave.recompute_planned_totals();
    }

    fn plan_epoch_waves(
        &mut self,
        epoch_filename: String,
        epoch_doc: EpochDocument,
        seen_event_ids: &mut HashSet<Uuid>,
        out_waves: &mut Vec<PullWave>,
    ) -> StorageResult<()> {
        let mut normalized_epoch_locs: Vec<PackObjectLoc> =
            Vec::with_capacity(epoch_doc.object_locations.len());
        let mut epoch_loc_index: HashMap<(String, String), PackObjectLoc> =
            HashMap::with_capacity(epoch_doc.object_locations.len());
        for mut loc in epoch_doc.object_locations {
            let kind = normalize_loc_kind(&loc.object_kind).to_string();
            loc.object_kind = kind.clone();
            epoch_loc_index.insert((kind, loc.object_hash.clone()), loc.clone());
            normalized_epoch_locs.push(loc);
        }

        let mut project_events: Vec<PulledEventWithWriter> = Vec::new();
        let mut session_groups: BTreeMap<SessionId, Vec<PulledEventWithWriter>> = BTreeMap::new();

        for ev in epoch_doc.events {
            if !seen_event_ids.insert(ev.event_id) {
                continue;
            }
            let writer_id = epoch_doc
                .event_writers
                .get(&ev.event_id)
                .cloned()
                .unwrap_or_else(|| infer_writer_from_event(&ev));
            let wrapped = PulledEventWithWriter {
                writer_device_id: writer_id,
                event: ev,
            };
            match &wrapped.event.payload {
                HwalEventPayload::ProjectUpsert { .. } => project_events.push(wrapped),
                HwalEventPayload::SessionUpsert { session_id, .. }
                | HwalEventPayload::HeadAdvance { session_id, .. }
                | HwalEventPayload::TagDelta { session_id, .. } => {
                    session_groups.entry(*session_id).or_default().push(wrapped);
                }
            }
        }

        let mut cur_wave = PullWave::default();
        if !project_events.is_empty() {
            let plan = self.compute_unit_plan(&cur_wave, &project_events)?;
            self.absorb_unit(
                &mut cur_wave,
                plan,
                project_events,
                Vec::new(),
                None,
                BTreeMap::new(),
            );
        }

        let mut cur_wave_has_sessions = false;
        for (_sid, sess_events) in session_groups {
            let mut plan = self.compute_unit_plan(&cur_wave, &sess_events)?;
            let cur_objs = cur_wave.planned_download_objects;
            let cur_bytes = cur_wave.planned_download_bytes;
            let would_exceed_objects = cur_objs > 0
                && plan.marginal_objects > 0
                && cur_objs.saturating_add(plan.marginal_objects) > self.max_wave_objects;
            let would_exceed_bytes = cur_bytes > 0
                && plan.marginal_bytes > 0
                && cur_bytes.saturating_add(plan.marginal_bytes) > self.max_wave_bytes;
            let at_cap = (cur_objs >= self.max_wave_objects || cur_bytes >= self.max_wave_bytes)
                && plan.marginal_objects > 0;
            let would_exceed_events = !cur_wave.events.is_empty()
                && cur_wave.events.len() + sess_events.len() > DEFAULT_PULL_WAVE_MAX_EVENTS;

            if cur_wave_has_sessions
                && (would_exceed_objects || would_exceed_bytes || at_cap || would_exceed_events)
            {
                let mut flushed = std::mem::take(&mut cur_wave);
                // Persist locators referenced by this partial epoch wave so OnDemand hydration
                // works immediately on committed sessions even before the final epoch wave.
                let mut wave_locs = Vec::new();
                for ph in &flushed.all_packs {
                    if let Some(loc) = epoch_loc_index.get(&("pack".to_string(), ph.to_string())) {
                        wave_locs.push(loc.clone());
                    }
                }
                for ch in &flushed.all_chunks {
                    if let Some(loc) = epoch_loc_index.get(&("chunk".to_string(), ch.to_string())) {
                        wave_locs.push(loc.clone());
                    }
                }
                flushed.object_locations.extend(wave_locs);
                out_waves.push(flushed);
                plan = self.compute_unit_plan(&cur_wave, &sess_events)?;
            }

            self.absorb_unit(
                &mut cur_wave,
                plan,
                sess_events,
                Vec::new(),
                None,
                BTreeMap::new(),
            );
            cur_wave_has_sessions = true;
        }

        // The final epoch wave commits ALL remaining epoch PackObjectLocs, `epoch_cursor`, and
        // `writer_watermarks` atomically.
        cur_wave.object_locations.extend(normalized_epoch_locs);
        cur_wave.commit_epoch_cursor = Some(epoch_filename);
        for (writer, wm) in epoch_doc.writer_watermarks {
            let entry = cur_wave
                .commit_writer_cursors
                .entry(writer)
                .or_insert_with(|| wm.clone());
            if wm > *entry {
                *entry = wm;
            }
        }
        cur_wave.recompute_planned_totals();
        out_waves.push(cur_wave);
        Ok(())
    }

    fn plan_wal_waves(
        &mut self,
        ordered_wals: Vec<PulledWalSegment>,
        seen_event_ids: &mut HashSet<Uuid>,
        out_waves: &mut Vec<PullWave>,
    ) -> StorageResult<()> {
        // Detect any rare cross-writer FK dependency pointing to a later WAL index (only possible
        // under synthetic mutual cross-writer clock-skew cycles) so a wave is never split mid-cycle.
        let mut project_first_idx: HashMap<ProjectId, usize> = HashMap::new();
        let mut session_first_idx: HashMap<SessionId, usize> = HashMap::new();
        for (idx, wal) in ordered_wals.iter().enumerate() {
            for ev in &wal.segment.events {
                match &ev.payload {
                    HwalEventPayload::ProjectUpsert { project_id, .. } => {
                        project_first_idx.entry(project_id.clone()).or_insert(idx);
                    }
                    HwalEventPayload::SessionUpsert { session_id, .. } => {
                        session_first_idx.entry(*session_id).or_insert(idx);
                    }
                    _ => {}
                }
            }
        }

        let mut deferred_until_idx: Option<usize> = None;
        let mut cur_wave = PullWave::default();

        for (idx, wal) in ordered_wals.into_iter().enumerate() {
            let mut max_dep_idx: Option<usize> = None;
            for ev in &wal.segment.events {
                match &ev.payload {
                    HwalEventPayload::SessionUpsert { project_id, .. } => {
                        if let Some(&def_idx) = project_first_idx.get(project_id) {
                            if def_idx > idx {
                                max_dep_idx = Some(max_dep_idx.map_or(def_idx, |m| m.max(def_idx)));
                            }
                        }
                    }
                    HwalEventPayload::HeadAdvance { session_id, .. }
                    | HwalEventPayload::TagDelta { session_id, .. } => {
                        if let Some(&def_idx) = session_first_idx.get(session_id) {
                            if def_idx > idx {
                                max_dep_idx = Some(max_dep_idx.map_or(def_idx, |m| m.max(def_idx)));
                            }
                        }
                    }
                    HwalEventPayload::ProjectUpsert { .. } => {}
                }
            }

            let seg_writer = wal.segment.writer_device_id;
            let mut wal_events: Vec<PulledEventWithWriter> =
                Vec::with_capacity(wal.segment.events.len());
            for ev in wal.segment.events {
                if seen_event_ids.insert(ev.event_id) {
                    wal_events.push(PulledEventWithWriter {
                        writer_device_id: seg_writer.clone(),
                        event: ev,
                    });
                }
            }

            let mut wal_locs: Vec<PackObjectLoc> =
                Vec::with_capacity(wal.segment.object_locations.len());
            for mut loc in wal.segment.object_locations {
                loc.object_kind = normalize_loc_kind(&loc.object_kind).to_string();
                wal_locs.push(loc);
            }

            let mut wal_cursor = BTreeMap::new();
            wal_cursor.insert(wal.writer_device_id, wal.filename);

            let mut plan = self.compute_unit_plan(&cur_wave, &wal_events)?;
            let cur_objs = cur_wave.planned_download_objects;
            let cur_bytes = cur_wave.planned_download_bytes;
            let would_exceed_objects = cur_objs > 0
                && plan.marginal_objects > 0
                && cur_objs.saturating_add(plan.marginal_objects) > self.max_wave_objects;
            let would_exceed_bytes = cur_bytes > 0
                && plan.marginal_bytes > 0
                && cur_bytes.saturating_add(plan.marginal_bytes) > self.max_wave_bytes;
            let at_cap = (cur_objs >= self.max_wave_objects || cur_bytes >= self.max_wave_bytes)
                && plan.marginal_objects > 0;
            let would_exceed_events = !cur_wave.events.is_empty()
                && cur_wave.events.len() + wal_events.len() > DEFAULT_PULL_WAVE_MAX_EVENTS;
            let fk_safe_to_flush = deferred_until_idx.is_none_or(|target| idx > target);

            if !cur_wave.is_empty()
                && fk_safe_to_flush
                && (would_exceed_objects || would_exceed_bytes || at_cap || would_exceed_events)
            {
                out_waves.push(std::mem::take(&mut cur_wave));
                deferred_until_idx = None;
                plan = self.compute_unit_plan(&cur_wave, &wal_events)?;
            }

            if let Some(dep) = max_dep_idx {
                deferred_until_idx = Some(deferred_until_idx.map_or(dep, |cur| cur.max(dep)));
            }

            self.absorb_unit(
                &mut cur_wave,
                plan,
                wal_events,
                wal_locs,
                None,
                wal_cursor,
            );
        }

        if !cur_wave.is_empty() {
            out_waves.push(cur_wave);
        }
        Ok(())
    }
}

/// Orders fetched WAL segments across writers while strictly guaranteeing:
/// 1. Monotonic ascending `filename` order within EVERY individual `writer_device_id` (a writer's
///    WALs are NEVER reordered);
/// 2. Causal HLC + cross-writer FK readiness order across multiple writers.
fn order_wals_fk_safe(
    db: &V2Database,
    epoch_defined_projects: &HashSet<ProjectId>,
    epoch_defined_sessions: &HashSet<SessionId>,
    fetched_wals: Vec<PulledWalSegment>,
) -> StorageResult<Vec<PulledWalSegment>> {
    if fetched_wals.is_empty() {
        return Ok(Vec::new());
    }

    let mut per_writer: BTreeMap<String, Vec<PulledWalSegment>> = BTreeMap::new();
    for wal in fetched_wals {
        per_writer
            .entry(wal.writer_device_id.clone())
            .or_default()
            .push(wal);
    }

    let mut queues: BTreeMap<String, VecDeque<PulledWalSegment>> = BTreeMap::new();
    for (writer, mut list) in per_writer {
        list.sort_by(|a, b| a.filename.cmp(&b.filename));
        queues.insert(writer, VecDeque::from(list));
    }

    // Fast path for single-writer pulls (already strictly sorted by filename).
    if queues.len() == 1 {
        let (_, only_queue) = queues.into_iter().next().unwrap();
        return Ok(only_queue.into_iter().collect());
    }

    let mut wal_defined_projects: HashSet<ProjectId> = HashSet::new();
    let mut wal_defined_sessions: HashSet<SessionId> = HashSet::new();
    for q in queues.values() {
        for wal in q {
            for ev in &wal.segment.events {
                match &ev.payload {
                    HwalEventPayload::ProjectUpsert { project_id, .. } => {
                        wal_defined_projects.insert(project_id.clone());
                    }
                    HwalEventPayload::SessionUpsert { session_id, .. } => {
                        wal_defined_sessions.insert(*session_id);
                    }
                    _ => {}
                }
            }
        }
    }

    let mut available_projects: HashSet<ProjectId> = epoch_defined_projects.clone();
    for pid in &wal_defined_projects {
        if !available_projects.contains(pid) && db.get_project(pid)?.is_some() {
            available_projects.insert(pid.clone());
        }
    }
    let mut available_sessions: HashSet<SessionId> = epoch_defined_sessions.clone();
    for sid in &wal_defined_sessions {
        if !available_sessions.contains(sid) && db.get_session(*sid)?.is_some() {
            available_sessions.insert(*sid);
        }
    }

    let total: usize = queues.values().map(VecDeque::len).sum();
    let mut ordered = Vec::with_capacity(total);

    while ordered.len() < total {
        let mut best_ready: Option<String> = None;
        let mut best_fallback: Option<String> = None;

        for (writer, q) in &queues {
            let Some(front) = q.front() else {
                continue;
            };

            let is_better = |cur_best: &Option<String>| -> bool {
                match cur_best {
                    None => true,
                    Some(prev_writer) => {
                        let prev = queues[prev_writer].front().unwrap();
                        (
                            front.segment.hlc_max,
                            front.writer_device_id.as_str(),
                            front.filename.as_str(),
                        ) < (
                            prev.segment.hlc_max,
                            prev.writer_device_id.as_str(),
                            prev.filename.as_str(),
                        )
                    }
                }
            };

            if is_better(&best_fallback) {
                best_fallback = Some(writer.clone());
            }

            let mut local_projects: HashSet<&ProjectId> = HashSet::new();
            let mut local_sessions: HashSet<SessionId> = HashSet::new();
            for ev in &front.segment.events {
                match &ev.payload {
                    HwalEventPayload::ProjectUpsert { project_id, .. } => {
                        local_projects.insert(project_id);
                    }
                    HwalEventPayload::SessionUpsert { session_id, .. } => {
                        local_sessions.insert(*session_id);
                    }
                    _ => {}
                }
            }

            let fk_ready = front.segment.events.iter().all(|ev| match &ev.payload {
                HwalEventPayload::SessionUpsert { project_id, .. } => {
                    !wal_defined_projects.contains(project_id)
                        || available_projects.contains(project_id)
                        || local_projects.contains(project_id)
                }
                HwalEventPayload::HeadAdvance { session_id, .. }
                | HwalEventPayload::TagDelta { session_id, .. } => {
                    !wal_defined_sessions.contains(session_id)
                        || available_sessions.contains(session_id)
                        || local_sessions.contains(session_id)
                }
                HwalEventPayload::ProjectUpsert { .. } => true,
            });

            if fk_ready && is_better(&best_ready) {
                best_ready = Some(writer.clone());
            }
        }

        let chosen_writer = best_ready
            .or(best_fallback)
            .expect("remaining WAL count > 0 guarantees at least one non-empty queue");
        let wal = queues
            .get_mut(&chosen_writer)
            .and_then(VecDeque::pop_front)
            .expect("chosen writer queue must be non-empty");
        for ev in &wal.segment.events {
            match &ev.payload {
                HwalEventPayload::ProjectUpsert { project_id, .. } => {
                    available_projects.insert(project_id.clone());
                }
                HwalEventPayload::SessionUpsert { session_id, .. } => {
                    available_sessions.insert(*session_id);
                }
                _ => {}
            }
        }
        ordered.push(wal);
    }

    Ok(ordered)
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

fn should_batch_fetch_mirror_packfile(
    store_kind: RemoteKind,
    chunks_in_pack: usize,
    needed_bytes: u64,
    est_pack_bytes: u64,
) -> bool {
    match store_kind {
        // Local/InMemory stores have zero subprocess or HTTP RTT cost for `get_range`,
        // preserving true zero-read-amplification byte-range semantics.
        RemoteKind::Local => false,
        // Rclone's `get_range` spawns a cold `rclone cat --offset` subprocess per chunk,
        // whereas `get_many` fetches all packfiles in a single `rclone copy --files-from-raw`.
        RemoteKind::Rclone => true,
        // Remote HTTP/cloud stores (S3, R2, OSS, WebDAV, GDrive, etc.):
        // Batch-fetch whole `.hpak` whenever multiple chunks or >= 25% of the pack are needed,
        // or the packfile is <= 16 MiB; fall back to `get_range` only for a single small chunk
        // inside a huge (> 16 MiB) packfile.
        _ => {
            chunks_in_pack >= 2
                || (est_pack_bytes > 0 && needed_bytes.saturating_mul(4) >= est_pack_bytes)
                || (est_pack_bytes > 0 && est_pack_bytes <= MIRROR_BATCH_PACKFILE_MAX_BYTES)
        }
    }
}

fn persist_hydrated_chunks_tx(
    db: &V2Database,
    remote_name: &str,
    persisted: &[(ContentHash, u64, u64)],
) -> StorageResult<()> {
    if persisted.is_empty() {
        return Ok(());
    }
    let now_iso = Utc::now().to_rfc3339();
    db.with_immediate_tx(|tx| {
        for (chunk_hash, raw_bytes, wire_bytes) in persisted {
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
        Ok(())
    })?;
    Ok(())
}

fn partition_mirror_fetch_waves(
    groups: Vec<(MirrorPackfileFetchGroup, u64)>,
    max_count: usize,
    max_bytes: u64,
) -> Vec<Vec<MirrorPackfileFetchGroup>> {
    let max_count = max_count.max(1);
    let max_bytes = max_bytes.max(1);
    let mut waves: Vec<Vec<MirrorPackfileFetchGroup>> = Vec::new();
    let mut cur_wave: Vec<MirrorPackfileFetchGroup> = Vec::new();
    let mut cur_bytes: u64 = 0;

    for (group, est_bytes) in groups {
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
        cur_wave.push(group);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mode_a::layout::{VaultManifest, VAULT_MANIFEST_KEY, VAULT_PROTOCOL_VERSION};
    use crate::stores::slice_range_bytes;
    use crate::{ObjectMeta, ObjectPayload, ObjectStore, PutOptions, PutReceipt, VerifyReport};
    use huma_core::cas::encode_hchk1;
    use huma_core::hash::{hash_chunk, hash_snapshot, sha256_hex, SnapshotHashInput};
    use huma_core::ids::HarnessId;
    use huma_core::model::{
        ArtifactEntry, HeadStatus, Project, ProjectKind, Session, SessionHead, SessionVisibility,
        SnapshotKind, SnapshotObject,
    };
    use huma_core::packfile::{encode_mirror_packfile, PackfileEntryInput};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::RwLock as StdRwLock;
    use std::time::Duration;
    use tempfile::TempDir;

    struct CountingMockStore {
        kind: RemoteKind,
        objects: StdRwLock<BTreeMap<String, Vec<u8>>>,
        get_many_calls: AtomicUsize,
        get_many_keys_total: AtomicUsize,
        get_range_calls: AtomicUsize,
        vault_get_calls: AtomicUsize,
        vault_delay: Duration,
    }

    impl CountingMockStore {
        fn new(kind: RemoteKind) -> Self {
            Self {
                kind,
                objects: StdRwLock::new(BTreeMap::new()),
                get_many_calls: AtomicUsize::new(0),
                get_many_keys_total: AtomicUsize::new(0),
                get_range_calls: AtomicUsize::new(0),
                vault_get_calls: AtomicUsize::new(0),
                vault_delay: Duration::ZERO,
            }
        }

        fn with_vault_delay(mut self, delay: Duration) -> Self {
            self.vault_delay = delay;
            self
        }

        fn insert_raw(&self, key: impl Into<String>, bytes: Vec<u8>) {
            self.objects.write().unwrap().insert(key.into(), bytes);
        }

        fn remove_raw(&self, key: &str) -> Option<Vec<u8>> {
            self.objects.write().unwrap().remove(key)
        }

        fn seed_plaintext_vault_manifest(&self) {
            let manifest = VaultManifest {
                protocol_version: VAULT_PROTOCOL_VERSION,
                encrypted: false,
                enc_tier: None,
                key_id: None,
                key_hint: None,
                vault_keys: Vec::new(),
                created_at: "2026-12-05T00:00:00Z".to_string(),
            };
            self.insert_raw(
                VAULT_MANIFEST_KEY,
                serde_json::to_vec_pretty(&manifest).unwrap(),
            );
        }

        fn reset_counters(&self) {
            self.get_many_calls.store(0, Ordering::SeqCst);
            self.get_many_keys_total.store(0, Ordering::SeqCst);
            self.get_range_calls.store(0, Ordering::SeqCst);
            self.vault_get_calls.store(0, Ordering::SeqCst);
        }

        fn get_many_calls(&self) -> usize {
            self.get_many_calls.load(Ordering::SeqCst)
        }

        fn get_many_keys_total(&self) -> usize {
            self.get_many_keys_total.load(Ordering::SeqCst)
        }

        fn get_range_calls(&self) -> usize {
            self.get_range_calls.load(Ordering::SeqCst)
        }

        fn vault_get_calls(&self) -> usize {
            self.vault_get_calls.load(Ordering::SeqCst)
        }
    }

    #[async_trait::async_trait]
    impl ObjectStore for CountingMockStore {
        fn kind(&self) -> RemoteKind {
            self.kind
        }

        fn supports_conditional_put(&self) -> bool {
            false
        }

        async fn verify(&self) -> StorageResult<VerifyReport> {
            Ok(VerifyReport {
                ok: true,
                kind: self.kind,
                latency_ms: 0,
                supports_conditional_put: false,
                details: None,
            })
        }

        async fn get(&self, key: &str) -> StorageResult<Option<ObjectPayload>> {
            if key == VAULT_MANIFEST_KEY {
                self.vault_get_calls.fetch_add(1, Ordering::SeqCst);
                if !self.vault_delay.is_zero() {
                    tokio::time::sleep(self.vault_delay).await;
                }
            }
            let bytes = self.objects.read().unwrap().get(key).cloned();
            Ok(bytes.map(|b| ObjectPayload {
                bytes: b,
                etag: None,
                content_type: None,
                last_modified: None,
            }))
        }

        async fn get_many(
            &self,
            keys: &[String],
            _concurrency: usize,
        ) -> StorageResult<HashMap<String, Option<ObjectPayload>>> {
            self.get_many_calls.fetch_add(1, Ordering::SeqCst);
            self.get_many_keys_total
                .fetch_add(keys.len(), Ordering::SeqCst);
            let guard = self.objects.read().unwrap();
            let mut out = HashMap::with_capacity(keys.len());
            for key in keys {
                let payload = guard.get(key).cloned().map(|b| ObjectPayload {
                    bytes: b,
                    etag: None,
                    content_type: None,
                    last_modified: None,
                });
                out.insert(key.clone(), payload);
            }
            Ok(out)
        }

        async fn get_range(
            &self,
            key: &str,
            offset: u64,
            length: u64,
        ) -> StorageResult<Option<Vec<u8>>> {
            self.get_range_calls.fetch_add(1, Ordering::SeqCst);
            let guard = self.objects.read().unwrap();
            let Some(bytes) = guard.get(key) else {
                return Ok(None);
            };
            Ok(Some(slice_range_bytes(bytes, offset, length)?))
        }

        async fn put(
            &self,
            key: &str,
            bytes: Vec<u8>,
            _opts: PutOptions,
        ) -> StorageResult<PutReceipt> {
            let len = bytes.len() as u64;
            let existed = self
                .objects
                .write()
                .unwrap()
                .insert(key.to_string(), bytes)
                .is_some();
            Ok(PutReceipt {
                key: key.to_string(),
                etag: None,
                bytes_written: len,
                created: !existed,
            })
        }

        async fn exists(&self, key: &str) -> StorageResult<bool> {
            Ok(self.objects.read().unwrap().contains_key(key))
        }

        async fn list_prefix(&self, prefix: &str) -> StorageResult<Vec<ObjectMeta>> {
            let guard = self.objects.read().unwrap();
            Ok(guard
                .iter()
                .filter(|(k, _)| k.starts_with(prefix))
                .map(|(k, v)| ObjectMeta {
                    key: k.clone(),
                    size_bytes: v.len() as u64,
                    etag: None,
                    last_modified: None,
                })
                .collect())
        }

        async fn delete(&self, key: &str) -> StorageResult<()> {
            self.objects.write().unwrap().remove(key);
            Ok(())
        }
    }

    fn make_chunk_entry(seed: usize) -> (ContentHash, Vec<u8>, PackfileEntryInput) {
        let mut raw = vec![0u8; 4096];
        for (i, b) in raw.iter_mut().enumerate() {
            *b = ((seed * 37 + i * 13) & 0xff) as u8;
        }
        let hash = hash_chunk(&raw);
        let wire = encode_hchk1(&raw, 1).unwrap();
        let entry = PackfileEntryInput {
            kind: PackObjectKind::Chunk,
            hash: hash.to_string(),
            raw_bytes: wire.len() as u64,
            bytes: wire,
        };
        (hash, raw, entry)
    }

    fn seed_session_with_mirror_chunks(
        db: &V2Database,
        clock: &HlcClock,
        project_id: &ProjectId,
        conv_id: &str,
        chunk_hashes: Vec<ContentHash>,
        total_raw_bytes: u64,
    ) -> (SessionId, HeadId) {
        let session_id = SessionId::new_random_v7();
        let head_id = HeadId::new("pc-remote", HarnessId::Antigravity, "main");
        let created_at = "2026-12-05T08:00:00Z".to_string();
        let content_sha256 = hash_chunk(conv_id.as_bytes());

        let artifacts = vec![ArtifactEntry {
            relative_path: ".huma-native/antigravity/conversation.db".to_string(),
            artifact_kind: ArtifactKind::NativeMirror,
            content_sha256,
            size_bytes: total_raw_bytes,
            mime_type: Some("application/vnd.sqlite3".to_string()),
            chunk_hashes,
            dlp_status: DlpStatus::Clean,
        }];
        let snap_hash = hash_snapshot(&SnapshotHashInput {
            session_id,
            head_id: head_id.clone(),
            parent_snapshot_hash: None,
            tip_turn_hash: None,
            snapshot_kind: SnapshotKind::HeadLatest,
            checkpoint_name: None,
            context_blob_sha256: None,
            artifacts: artifacts.clone(),
            created_at: created_at.clone(),
        })
        .unwrap();

        let snap_hlc = clock.tick();
        let snapshot = SnapshotObject {
            snapshot_hash: snap_hash.clone(),
            session_id,
            head_id: head_id.clone(),
            parent_snapshot_hash: None,
            tip_turn_hash: None,
            snapshot_kind: SnapshotKind::HeadLatest,
            checkpoint_name: None,
            context_blob_sha256: None,
            artifacts,
            pack_hash: None,
            created_at: created_at.clone(),
            hlc: snap_hlc,
        };

        let sess_hlc = clock.tick();
        let session = Session {
            session_id,
            org_id: huma_core::ids::OrgId::local(),
            project_id: project_id.clone(),
            display_slug: conv_id.to_string(),
            title: format!("Session {conv_id}"),
            title_hlc: sess_hlc,
            origin_harness: HarnessId::Antigravity,
            origin_conversation_id: Some(conv_id.to_string()),
            origin_device_id: "pc-remote".to_string(),
            visibility: SessionVisibility::Private,
            visibility_hlc: sess_hlc,
            archived: false,
            archived_hlc: sess_hlc,
            created_at: created_at.clone(),
            updated_hlc: sess_hlc,
        };
        let head = SessionHead {
            session_id,
            head_id: head_id.clone(),
            owner_device_id: "pc-remote".to_string(),
            owner_actor_id: None,
            harness: HarnessId::Antigravity,
            source_conversation_id: Some(conv_id.to_string()),
            head_snapshot_hash: Some(snap_hash),
            tip_turn_hash: None,
            forked_from: None,
            status: HeadStatus::Active,
            turn_count: 1,
            artifact_count: 1,
            has_native_mirror: true,
            native_mirror_hydrated: false,
            native_mirror_redacted: false,
            last_turn_at: Some(created_at),
            updated_hlc: clock.tick(),
        };

        db.upsert_session(&session).unwrap();
        db.insert_snapshot(&snapshot).unwrap();
        db.upsert_head(&head).unwrap();
        (session_id, head_id)
    }

    fn seed_test_project(db: &V2Database, clock: &HlcClock) -> ProjectId {
        let project_id = ProjectId::new("git-aaaa111122223333").unwrap();
        let hlc = clock.tick();
        db.upsert_project(&Project {
            project_id: project_id.clone(),
            org_id: huma_core::ids::OrgId::local(),
            name: "rc1-test-proj".to_string(),
            name_hlc: hlc,
            kind: ProjectKind::Git,
            git_root_commit: Some("1111111111111111111111111111111111111111".to_string()),
            git_remote_url: None,
            harnesses: vec![HarnessId::Antigravity],
            created_at: "2026-12-05T08:00:00Z".to_string(),
            updated_hlc: hlc,
        })
        .unwrap();
        project_id
    }

    fn register_mirror_packfile(
        store: &CountingMockStore,
        db: &V2Database,
        remote_name: &str,
        clock: &HlcClock,
        entries: &[PackfileEntryInput],
    ) -> String {
        let encoded = encode_mirror_packfile(entries).unwrap();
        let pf_hash = sha256_hex(&encoded.bytes);
        let pf_key =
            layout::packfile_key("pc-remote", PackClass::Mirror, clock.tick(), &pf_hash).unwrap();
        store.insert_raw(pf_key.clone(), encoded.bytes);
        let now = "2026-12-05T08:00:00Z";
        for span in &encoded.spans {
            let loc = PackObjectLoc {
                object_kind: "chunk".to_string(),
                object_hash: span.hash.clone(),
                packfile_key: pf_key.clone(),
                offset: span.offset,
                length: span.length,
                pack_class: PackClass::Mirror,
                wire_bytes: u64::from(span.length),
            };
            db.upsert_remote_object(&RemoteObjectRecord::from_pack_loc(remote_name, &loc, now))
                .unwrap();
        }
        pf_key
    }

    #[tokio::test]
    async fn rclone_hydrate_head_batches_20_chunks_across_2_hpaks_in_single_get_many() {
        let tmp = TempDir::new().unwrap();
        let db = V2Database::open(tmp.path().join("index.db")).unwrap();
        let cas = LocalCasStore::open(tmp.path()).unwrap();
        let clock = HlcClock::for_device("pc-local");
        let project_id = seed_test_project(&db, &clock);

        let store = Arc::new(CountingMockStore::new(RemoteKind::Rclone));
        store.seed_plaintext_vault_manifest();

        // Build 20 chunks for Session A across 2 `.hpak` files (10 each) + 2 sibling chunks in pack 1.
        let mut pack1_entries = Vec::new();
        let mut pack2_entries = Vec::new();
        let mut expected_a: Vec<(ContentHash, Vec<u8>)> = Vec::new();
        let mut expected_sibling: Vec<(ContentHash, Vec<u8>)> = Vec::new();

        for idx in 0..10usize {
            let (hash, raw, entry) = make_chunk_entry(idx);
            expected_a.push((hash, raw));
            pack1_entries.push(entry);
        }
        for idx in 100..102usize {
            let (hash, raw, entry) = make_chunk_entry(idx);
            expected_sibling.push((hash, raw));
            pack1_entries.push(entry);
        }
        for idx in 10..20usize {
            let (hash, raw, entry) = make_chunk_entry(idx);
            expected_a.push((hash, raw));
            pack2_entries.push(entry);
        }

        let _pf1 = register_mirror_packfile(&store, &db, "origin", &clock, &pack1_entries);
        let _pf2 = register_mirror_packfile(&store, &db, "origin", &clock, &pack2_entries);

        let session_a_hashes: Vec<ContentHash> =
            expected_a.iter().map(|(h, _)| h.clone()).collect();
        let (sid_a, hid_a) = seed_session_with_mirror_chunks(
            &db,
            &clock,
            &project_id,
            "conv-rclone-20-chunks",
            session_a_hashes,
            (expected_a.len() * 4096) as u64,
        );

        let sibling_hashes: Vec<ContentHash> =
            expected_sibling.iter().map(|(h, _)| h.clone()).collect();
        let (sid_b, hid_b) = seed_session_with_mirror_chunks(
            &db,
            &clock,
            &project_id,
            "conv-rclone-sibling",
            sibling_hashes,
            (expected_sibling.len() * 4096) as u64,
        );

        let catalog = Arc::new(ModeACatalog::new(store.clone()));
        let engine = ModeASyncEngine::new(catalog);

        store.reset_counters();
        let rep = engine
            .hydrate_head_on_demand(&db, &cas, "origin", sid_a, &hid_a)
            .await
            .unwrap();

        assert_eq!(
            store.get_many_calls(),
            1,
            "Rclone hydration across 2 Mirror .hpak files MUST issue exactly 1 get_many call"
        );
        assert_eq!(store.get_many_keys_total(), 2);
        assert_eq!(
            store.get_range_calls(),
            0,
            "Rclone hydration MUST NOT spawn per-chunk get_range subprocesses"
        );
        assert_eq!(store.vault_get_calls(), 1);
        assert_eq!(rep.chunks_fetched, 20);
        assert_eq!(rep.chunks_already_local, 0);
        assert!(rep.native_mirror_hydrated);

        // Verify all 20 chunks exist in CAS and match exact SHA-256 + raw bytes.
        for (hash, expected_raw) in &expected_a {
            let actual_raw = cas.read_chunk_raw(hash.as_str()).unwrap().unwrap();
            assert_eq!(&actual_raw, expected_raw);
            assert_eq!(hash_chunk(&actual_raw), *hash);
            let local_rec = db.get_local_chunk(hash).unwrap().unwrap();
            assert!(local_rec.cached_locally);
        }

        // Bonus: sibling chunks in pack 1 were opportunistically verified & cached, so
        // hydrating Session B next requires ZERO network calls!
        store.reset_counters();
        let rep_b = engine
            .hydrate_head_on_demand(&db, &cas, "origin", sid_b, &hid_b)
            .await
            .unwrap();
        assert_eq!(store.get_many_calls(), 0);
        assert_eq!(store.get_range_calls(), 0);
        assert_eq!(rep_b.chunks_fetched, 0);
        assert_eq!(rep_b.chunks_already_local, 2);
        assert!(rep_b.native_mirror_hydrated);
        for (hash, expected_raw) in &expected_sibling {
            let actual_raw = cas.read_chunk_raw(hash.as_str()).unwrap().unwrap();
            assert_eq!(&actual_raw, expected_raw);
        }
    }

    #[tokio::test]
    async fn ensure_vault_manifest_singleflight_coalesces_concurrent_fetches() {
        let store = Arc::new(
            CountingMockStore::new(RemoteKind::Rclone).with_vault_delay(Duration::from_millis(40)),
        );
        store.seed_plaintext_vault_manifest();

        let (hash, _raw, entry) = make_chunk_entry(77);
        let encoded = encode_mirror_packfile(&[entry]).unwrap();
        let pf_key = "v2/packfiles/pc-remote/mirror-0001.hpak".to_string();
        let span = encoded.spans[0].clone();
        store.insert_raw(pf_key.clone(), encoded.bytes);

        let catalog = Arc::new(ModeACatalog::new(store.clone()));
        store.reset_counters();

        // Fire 8 concurrent cold range fetches; singleflight guard must coalesce all of them
        // into a single `v2/vault.json` GET!
        let mut tasks = Vec::new();
        for _ in 0..8 {
            let cat = catalog.clone();
            let key = pf_key.clone();
            let h = hash.to_string();
            let off = span.offset;
            let len = span.length;
            tasks.push(tokio::spawn(async move {
                cat.fetch_mirror_chunk_range(&key, off, len, &h).await
            }));
        }
        for handle in tasks {
            handle.await.unwrap().unwrap();
        }

        assert_eq!(
            store.vault_get_calls(),
            1,
            "concurrent cold calls must fetch v2/vault.json exactly once"
        );
    }

    #[tokio::test]
    async fn hydrate_head_persists_completed_packfile_incrementally_before_later_error() {
        let tmp = TempDir::new().unwrap();
        let db = V2Database::open(tmp.path().join("index.db")).unwrap();
        let cas = LocalCasStore::open(tmp.path()).unwrap();
        let clock = HlcClock::for_device("pc-local");
        let project_id = seed_test_project(&db, &clock);

        let store = Arc::new(CountingMockStore::new(RemoteKind::Rclone));
        store.seed_plaintext_vault_manifest();

        let mut pack1_entries = Vec::new();
        let mut pack2_entries = Vec::new();
        let mut all_hashes = Vec::new();
        let mut pack1_hashes = Vec::new();
        for idx in 0..5usize {
            let (h, _, e) = make_chunk_entry(200 + idx);
            all_hashes.push(h.clone());
            pack1_hashes.push(h);
            pack1_entries.push(e);
        }
        for idx in 5..10usize {
            let (h, _, e) = make_chunk_entry(200 + idx);
            all_hashes.push(h);
            pack2_entries.push(e);
        }

        let pf1 = register_mirror_packfile(&store, &db, "origin", &clock, &pack1_entries);
        let pf2 = register_mirror_packfile(&store, &db, "origin", &clock, &pack2_entries);
        // Ensure deterministic order: pf1 < pf2 (since clock ticked monotonically).
        assert!(pf1 < pf2);

        let (sid, hid) = seed_session_with_mirror_chunks(
            &db,
            &clock,
            &project_id,
            "conv-incremental-recovery",
            all_hashes,
            10 * 4096,
        );

        // Simulate packfile #2 failing/missing on attempt #1.
        let saved_pf2 = store.remove_raw(&pf2).unwrap();

        let catalog = Arc::new(ModeACatalog::new(store.clone()));
        let engine = ModeASyncEngine::new(catalog);

        let err = engine
            .hydrate_head_on_demand(&db, &cas, "origin", sid, &hid)
            .await
            .unwrap_err();
        assert!(matches!(err, StorageError::NotFound { .. }));

        // Packfile #1's 5 chunks MUST already be durably persisted in CAS and SQLite!
        for h in &pack1_hashes {
            assert!(cas.has_chunk(h.as_str()));
            let rec = db.get_local_chunk(h).unwrap().unwrap();
            assert!(rec.cached_locally);
        }

        // Restore packfile #2 and retry: only packfile #2 is fetched (1 key in get_many)!
        store.insert_raw(pf2, saved_pf2);
        store.reset_counters();
        let rep = engine
            .hydrate_head_on_demand(&db, &cas, "origin", sid, &hid)
            .await
            .unwrap();
        assert_eq!(store.get_many_calls(), 1);
        assert_eq!(store.get_many_keys_total(), 1);
        assert_eq!(rep.chunks_already_local, 5);
        assert_eq!(rep.chunks_fetched, 5);
        assert!(rep.native_mirror_hydrated);
    }

    #[tokio::test]
    async fn s3_single_tiny_chunk_in_huge_packfile_uses_get_range_fallback() {
        let tmp = TempDir::new().unwrap();
        let db = V2Database::open(tmp.path().join("index.db")).unwrap();
        let cas = LocalCasStore::open(tmp.path()).unwrap();
        let clock = HlcClock::for_device("pc-local");
        let project_id = seed_test_project(&db, &clock);

        let store = Arc::new(CountingMockStore::new(RemoteKind::S3));
        store.seed_plaintext_vault_manifest();

        let (target_hash, target_raw, entry) = make_chunk_entry(300);
        let pf_key = register_mirror_packfile(&store, &db, "origin", &clock, &[entry]);

        // Add a sibling remote_object locator at offset 20 MiB so estimated packfile size > 16 MiB.
        let fake_sibling_hash = hash_chunk(b"huge-pack-sentinel");
        db.upsert_remote_object(&RemoteObjectRecord::from_pack_loc(
            "origin",
            &PackObjectLoc {
                object_kind: "chunk".to_string(),
                object_hash: fake_sibling_hash.to_string(),
                packfile_key: pf_key,
                offset: 20 * 1024 * 1024,
                length: 4096,
                pack_class: PackClass::Mirror,
                wire_bytes: 4096,
            },
            "2026-12-05T08:00:00Z",
        ))
        .unwrap();

        let (sid, hid) = seed_session_with_mirror_chunks(
            &db,
            &clock,
            &project_id,
            "conv-s3-tiny-range",
            vec![target_hash.clone()],
            4096,
        );

        let catalog = Arc::new(ModeACatalog::new(store.clone()));
        let engine = ModeASyncEngine::new(catalog);

        store.reset_counters();
        let rep = engine
            .hydrate_head_on_demand(&db, &cas, "origin", sid, &hid)
            .await
            .unwrap();

        assert_eq!(store.get_range_calls(), 1);
        assert_eq!(store.get_many_calls(), 0);
        assert_eq!(rep.chunks_fetched, 1);
        assert!(rep.native_mirror_hydrated);
        assert_eq!(
            cas.read_chunk_raw(target_hash.as_str()).unwrap().unwrap(),
            target_raw
        );
    }
}
