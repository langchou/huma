//! Mode A Per-Writer Partitioned WAL [`SyncCatalog`] implementation (`ARCHITECTURE_V2.md` §5.2,
//! ADR-7).
//!
//! - **`push_events`**: Strictly Append-Only (0 locks, 0 conditional puts, 0 deletes, 0 `exists()` calls).
//! - **`pull_events`**: Cold start from highest valid numbered `.hepoch` baseline (compatible with
//!   non-CAS backends like Google Drive & rclone) + incremental `cursor.json` fast-skip.
//! - **`compact_explicit`**: User-triggered immutable `.hepoch` baseline generation (Zstd level 9
//!   default, supports `dry_run: true`, NEVER deletes WAL segments).
//! - **`gc_explicit`**: User-triggered 7-day grace-period deletion of superseded WALs & orphan
//!   chunks (supports `dry_run: true`).

use crate::mode_a::codec::VaultEncryptionConfig;
use crate::mode_a::layout::{
    self, EpochDocument, ParsedEpochKey, ParsedWalKey, VaultManifest, WriterCursor, CHUNKS_PREFIX,
    EPOCHS_PREFIX, HEPOCH_FORMAT_V1, VAULT_MANIFEST_KEY, WRITERS_PREFIX,
};
use crate::{
    CompactOptions, CompactReport, GcOptions, GcReport, ObjectMeta, ObjectStore, PullBatch,
    PushAck, PushBatch, PutOptions, RemoteKind, StorageError, StorageResult, SyncCatalog,
    SyncCursorSet,
};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use futures_util::stream::{self, StreamExt, TryStreamExt};
use huma_core::cas::{decode_hchk1, decode_hpack1};
use huma_core::error::CoreError;
use huma_core::hash::{hash_chunk, sha256_hex};
use huma_core::hlc::Hlc;
use huma_core::ids::{ContentHash, HarnessId, ProjectId, SessionId};
use huma_core::model::{HwalEvent, HwalEventPayload, HwalSegment, ProjectKind, TagOp};
use huma_core::wal::{deserialize_hwal_segment, serialize_hwal_segment};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use tokio::sync::RwLock;
use uuid::Uuid;

const DEFAULT_CONCURRENCY: usize = 8;
const DEFAULT_WAL_ZSTD_LEVEL: i32 = 3;

/// Tuning options for [`ModeACatalog`].
#[derive(Debug, Clone)]
pub struct ModeACatalogOptions {
    pub concurrency: usize,
    pub wal_zstd_level: i32,
}

impl Default for ModeACatalogOptions {
    fn default() -> Self {
        Self {
            concurrency: DEFAULT_CONCURRENCY,
            wal_zstd_level: DEFAULT_WAL_ZSTD_LEVEL,
        }
    }
}

/// Pulled [`HwalEvent`] annotated with its originating `writer_device_id`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PulledEventWithWriter {
    pub writer_device_id: String,
    pub event: HwalEvent,
}

/// Detailed pull result preserving per-event `writer_device_id` attribution for
/// [`crate::mode_a::ModeASyncEngine`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DetailedPullBatch {
    pub events: Vec<PulledEventWithWriter>,
    pub updated_cursors: SyncCursorSet,
    pub has_more: bool,
}

/// Detailed push result including exact cloud wire bytes written during `push_events`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetailedPushAck {
    pub ack: PushAck,
    pub wire_bytes_uploaded: u64,
}

/// Mode A Zero-Server Per-Writer WAL [`SyncCatalog`] backed by any [`ObjectStore`].
pub struct ModeACatalog {
    store: Arc<dyn ObjectStore>,
    encryption: VaultEncryptionConfig,
    options: ModeACatalogOptions,
    verified_vault: RwLock<Option<VaultManifest>>,
    /// In-memory set of object keys known to exist on the remote (avoids redundant uploads
    /// without ever issuing remote `exists()` calls).
    known_remote_keys: RwLock<HashSet<String>>,
}

impl std::fmt::Debug for ModeACatalog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModeACatalog")
            .field("store_kind", &self.store.kind())
            .field("encryption", &self.encryption)
            .field("options", &self.options)
            .finish()
    }
}

impl ModeACatalog {
    pub fn new(store: Arc<dyn ObjectStore>) -> Self {
        Self::with_encryption(store, VaultEncryptionConfig::Plaintext)
    }

    pub fn with_encryption(
        store: Arc<dyn ObjectStore>,
        encryption: VaultEncryptionConfig,
    ) -> Self {
        Self::with_options(store, encryption, ModeACatalogOptions::default())
    }

    pub fn with_options(
        store: Arc<dyn ObjectStore>,
        encryption: VaultEncryptionConfig,
        mut options: ModeACatalogOptions,
    ) -> Self {
        if options.concurrency == 0 {
            options.concurrency = DEFAULT_CONCURRENCY;
        }
        Self {
            store,
            encryption,
            options,
            verified_vault: RwLock::new(None),
            known_remote_keys: RwLock::new(HashSet::new()),
        }
    }

    pub fn store(&self) -> &Arc<dyn ObjectStore> {
        &self.store
    }

    pub fn encryption(&self) -> &VaultEncryptionConfig {
        &self.encryption
    }

    pub fn concurrency(&self) -> usize {
        self.options.concurrency
    }

    /// Returns the effective upload concurrency for this store, applying a conservative cap (`<= 4`)
    /// for rate-limited backends such as `rclone://` and Google Drive.
    fn effective_upload_concurrency(&self) -> usize {
        let base = self.options.concurrency.max(1);
        match self.store.kind() {
            RemoteKind::Rclone | RemoteKind::GDrive => base.min(4),
            _ => base,
        }
    }

    /// Seeds keys already known to exist on the remote (e.g. from local SQLite `remote_objects`).
    pub async fn seed_known_remote_keys<I>(&self, keys: I)
    where
        I: IntoIterator<Item = String>,
    {
        let mut guard = self.known_remote_keys.write().await;
        guard.extend(keys);
    }

    /// Fetches and parses `v2/vault.json` directly from the underlying [`ObjectStore`], if present.
    pub async fn fetch_vault_manifest(&self) -> StorageResult<Option<VaultManifest>> {
        let Some(payload) = self.store.get(VAULT_MANIFEST_KEY).await? else {
            return Ok(None);
        };
        let manifest: VaultManifest = serde_json::from_slice(&payload.bytes)?;
        Ok(Some(manifest))
    }

    /// Ensures `v2/vault.json` matches this client's encryption mode (creating it on first push
    /// when `allow_create == true`). Prevents plaintext leakage into encrypted vaults and catches
    /// wrong passphrases/keys immediately before any objects are written or read.
    async fn ensure_vault_manifest(&self, allow_create: bool) -> StorageResult<Option<VaultManifest>> {
        if let Some(cached) = self.verified_vault.read().await.clone() {
            return Ok(Some(cached));
        }

        if let Some(existing) = self.fetch_vault_manifest().await? {
            self.encryption.validate_manifest(&existing).await?;
            *self.verified_vault.write().await = Some(existing.clone());
            return Ok(Some(existing));
        }

        if !allow_create {
            return Ok(None);
        }

        let manifest = self.encryption.build_initial_manifest().await?;
        let bytes = serde_json::to_vec_pretty(&manifest)?;
        let opts = PutOptions {
            content_type: Some("application/json".to_string()),
            if_none_match: false,
            if_match: None,
            metadata: BTreeMap::new(),
        };
        self.store.put(VAULT_MANIFEST_KEY, bytes, opts).await?;
        *self.verified_vault.write().await = Some(manifest.clone());
        Ok(Some(manifest))
    }

    /// Reads and parses a specific writer's `v2/writers/<deviceId>/cursor.json` pointer.
    pub async fn read_writer_cursor(&self, writer_device_id: &str) -> StorageResult<Option<WriterCursor>> {
        let key = layout::writer_cursor_key(writer_device_id)?;
        let Some(payload) = self.store.get(&key).await? else {
            return Ok(None);
        };
        let cursor: WriterCursor = serde_json::from_slice(&payload.bytes)?;
        Ok(Some(cursor))
    }

    /// Pushes a batch strictly append-only and returns both [`PushAck`] and total cloud wire bytes.
    pub async fn push_events_detailed(&self, batch: PushBatch) -> StorageResult<DetailedPushAck> {
        let writer_id = layout::validate_writer_device_id(&batch.writer_device_id)?.to_string();
        self.ensure_vault_manifest(true).await?;

        let mut deduped_objects = 0usize;
        let mut upload_tasks: Vec<(String, Vec<u8>)> = Vec::new();
        let mut batch_seen: HashSet<String> = HashSet::new();

        {
            let known = self.known_remote_keys.read().await;
            for (chunk_hash, wire_bytes) in batch.chunks {
                let key = layout::chunk_key(&chunk_hash);
                if known.contains(&key) || !batch_seen.insert(key.clone()) {
                    deduped_objects += 1;
                    continue;
                }
                upload_tasks.push((key, wire_bytes));
            }
            for (pack_hash, wire_bytes) in batch.packs {
                let key = layout::pack_key(&pack_hash);
                if known.contains(&key) || !batch_seen.insert(key.clone()) {
                    deduped_objects += 1;
                    continue;
                }
                upload_tasks.push((key, wire_bytes));
            }
        }

        // Bounded concurrent encoding + batch append-only upload of immutable .hchk and .hpack
        // objects via `ObjectStore::put_many` (0 locks, 0 conditional puts, 0 exists() calls).
        let effective_concurrency = self.effective_upload_concurrency();
        let encoded_items: Vec<(String, Vec<u8>, PutOptions)> = stream::iter(upload_tasks)
            .map(|(key, cas_wire)| async move {
                let encoded = self.encryption.encode_cas_object(&cas_wire).await?;
                let opts = PutOptions {
                    content_type: Some("application/octet-stream".to_string()),
                    if_none_match: false,
                    if_match: None,
                    metadata: BTreeMap::new(),
                };
                Ok::<(String, Vec<u8>, PutOptions), StorageError>((key, encoded, opts))
            })
            .buffer_unordered(effective_concurrency)
            .try_collect()
            .await?;

        let uploaded_receipts = if encoded_items.is_empty() {
            Vec::new()
        } else {
            self.store
                .put_many(encoded_items, effective_concurrency)
                .await?
        };

        let mut wire_bytes_uploaded: u64 = uploaded_receipts.iter().map(|r| r.bytes_written).sum();

        if batch.events.is_empty() {
            if !uploaded_receipts.is_empty() {
                let mut known = self.known_remote_keys.write().await;
                for receipt in uploaded_receipts {
                    known.insert(receipt.key);
                }
            }
            return Ok(DetailedPushAck {
                ack: PushAck {
                    accepted_event_ids: Vec::new(),
                    cursor_value: String::new(),
                    server_seq: None,
                    deduped_objects,
                },
                wire_bytes_uploaded,
            });
        }

        let mut events = batch.events;
        events.sort_by(|a, b| a.hlc.cmp(&b.hlc).then_with(|| a.event_id.cmp(&b.event_id)));
        let accepted_event_ids: Vec<Uuid> = events.iter().map(|e| e.event_id).collect();
        let segment = HwalSegment::new(&writer_id, events)?;
        let raw_wal_json = serialize_hwal_segment(&segment)?;
        let encoded_wal = self
            .encryption
            .encode_document(&raw_wal_json, self.options.wal_zstd_level)
            .await?;

        let seg_uuid = Uuid::now_v7();
        let wal_filename = layout::wal_segment_filename(segment.hlc_max, seg_uuid);
        let wal_key = layout::wal_segment_key(&writer_id, &wal_filename)?;

        // Write immutable writer-owned WAL segment (0 locks, 0 conditional puts)
        let wal_receipt = self
            .store
            .put(
                &wal_key,
                encoded_wal,
                PutOptions {
                    content_type: Some("application/octet-stream".to_string()),
                    if_none_match: false,
                    if_match: None,
                    metadata: BTreeMap::new(),
                },
            )
            .await?;
        wire_bytes_uploaded += wal_receipt.bytes_written;

        // Only record uploaded chunks/packs as known-live on the remote AFTER the `.hwal`
        // segment referencing them is durably stored. If `.hwal` PUT fails, those objects
        // remain unreferenced orphans eligible for remote GC, so a later retry must re-upload
        // them instead of committing dangling chunk/pack references.
        if !uploaded_receipts.is_empty() {
            let mut known = self.known_remote_keys.write().await;
            for receipt in uploaded_receipts {
                known.insert(receipt.key);
            }
        }

        // Update writer's own cursor pointer (`v2/writers/<deviceId>/cursor.json`)
        let cursor_doc = WriterCursor {
            writer_device_id: writer_id.clone(),
            latest_wal: wal_filename.clone(),
            latest_hlc: segment.hlc_max,
            updated_at: Utc::now().to_rfc3339(),
        };
        let cursor_bytes = serde_json::to_vec(&cursor_doc)?;
        let cursor_key = layout::writer_cursor_key(&writer_id)?;
        let cur_receipt = self
            .store
            .put(
                &cursor_key,
                cursor_bytes,
                PutOptions {
                    content_type: Some("application/json".to_string()),
                    if_none_match: false,
                    if_match: None,
                    metadata: BTreeMap::new(),
                },
            )
            .await?;
        wire_bytes_uploaded += cur_receipt.bytes_written;

        Ok(DetailedPushAck {
            ack: PushAck {
                accepted_event_ids,
                cursor_value: wal_filename,
                server_seq: None,
                deduped_objects,
            },
            wire_bytes_uploaded,
        })
    }

    async fn load_latest_valid_epoch(&self) -> StorageResult<Option<(ParsedEpochKey, EpochDocument)>> {
        self.load_latest_valid_epoch_if_changed(None).await
    }

    async fn load_latest_valid_epoch_if_changed(
        &self,
        known_epoch_cursor: Option<&str>,
    ) -> StorageResult<Option<(ParsedEpochKey, EpochDocument)>> {
        let epoch_metas = self.store.list_prefix(EPOCHS_PREFIX).await?;
        let mut parsed_epochs: Vec<ParsedEpochKey> = epoch_metas
            .iter()
            .filter_map(|m| layout::parse_epoch_key(&m.key))
            .collect();
        parsed_epochs.sort_by(|a, b| {
            b.epoch_seq
                .cmp(&a.epoch_seq)
                .then_with(|| b.hlc_max.cmp(&a.hlc_max))
                .then_with(|| b.filename.cmp(&a.filename))
        });

        for ep_meta in parsed_epochs {
            // Avoid downloading the epoch payload when the highest valid candidate already
            // matches the caller's persisted `epoch_cursor`.
            if known_epoch_cursor == Some(ep_meta.filename.as_str()) {
                return Ok(None);
            }
            let key = layout::epoch_key(&ep_meta.filename);
            let Some(payload) = self.store.get(&key).await? else {
                continue;
            };
            let decoded = match self.encryption.decode_document(&payload.bytes).await {
                Ok(b) => b,
                Err(err @ StorageError::Auth(_)) => return Err(err),
                Err(_) => continue, // Skip corrupted epoch candidate and try previous valid epoch
            };
            let Ok(doc) = serde_json::from_slice::<EpochDocument>(&decoded) else {
                continue;
            };
            if doc.format != HEPOCH_FORMAT_V1 {
                continue;
            }
            return Ok(Some((ep_meta, doc)));
        }

        Ok(None)
    }

    async fn fetch_and_decode_wal(&self, key: &str) -> StorageResult<HwalSegment> {
        let Some(payload) = self.store.get(key).await? else {
            return Err(StorageError::NotFound {
                key: key.to_string(),
            });
        };
        let raw_json = self.encryption.decode_document(&payload.bytes).await?;
        let seg = deserialize_hwal_segment(&raw_json)?;
        Ok(seg)
    }

    /// Pulls delta events from `.hepoch` baseline (on cold start or whenever a newer valid epoch
    /// supersedes `cursor.epoch_cursor`) and per-writer `.hwal` segments, preserving each event's
    /// originating `writer_device_id`.
    pub async fn pull_events_detailed(
        &self,
        cursor: &SyncCursorSet,
    ) -> StorageResult<DetailedPullBatch> {
        self.ensure_vault_manifest(false).await?;

        let mut updated_cursors = cursor.clone();
        let mut collected: Vec<PulledEventWithWriter> = Vec::new();
        let mut seen_event_ids: HashSet<Uuid> = HashSet::new();

        // 1. Always list `v2/epochs/` metadata; whenever the highest valid `.hepoch` filename
        //    differs from `cursor.epoch_cursor`, fetch and idempotently include its events and
        //    advance `epoch_cursor` + `writer_cursors` so devices returning offline past a
        //    compaction + GC cycle recover 100% of GC'd WALs with zero data loss.
        if let Some((ep_meta, epoch_doc)) = self
            .load_latest_valid_epoch_if_changed(cursor.epoch_cursor.as_deref())
            .await?
        {
            updated_cursors.epoch_cursor = Some(ep_meta.filename);
            for (writer, wm) in epoch_doc.writer_watermarks {
                let entry = updated_cursors
                    .writer_cursors
                    .entry(writer)
                    .or_insert_with(|| wm.clone());
                if wm > *entry {
                    *entry = wm;
                }
            }
            for ev in epoch_doc.events {
                if seen_event_ids.insert(ev.event_id) {
                    let writer_id = epoch_doc
                        .event_writers
                        .get(&ev.event_id)
                        .cloned()
                        .unwrap_or_else(|| infer_writer_from_event(&ev));
                    collected.push(PulledEventWithWriter {
                        writer_device_id: writer_id,
                        event: ev,
                    });
                }
            }
        }

        // 2. Discover writers & WAL segments under `v2/writers/`
        let writer_objects = self.store.list_prefix(WRITERS_PREFIX).await?;
        let mut writer_cursors_present: BTreeSet<String> = BTreeSet::new();
        let mut writer_wals: BTreeMap<String, Vec<ParsedWalKey>> = BTreeMap::new();

        for meta in &writer_objects {
            if let Some(dev) = layout::parse_writer_cursor_key(&meta.key) {
                writer_cursors_present.insert(dev);
            } else if let Some(parsed_wal) = layout::parse_wal_segment_key(&meta.key) {
                writer_wals
                    .entry(parsed_wal.writer_device_id.clone())
                    .or_default()
                    .push(parsed_wal);
            }
        }

        // Fast-skip incremental check using each known writer's `cursor.json`
        let is_incremental = !cursor.writer_cursors.is_empty();
        let mut cursor_checked_unchanged: HashSet<String> = HashSet::new();
        if is_incremental {
            let writers_to_check: Vec<(String, String)> = writer_cursors_present
                .iter()
                .filter_map(|dev| {
                    updated_cursors
                        .writer_cursors
                        .get(dev)
                        .map(|wm| (dev.clone(), wm.clone()))
                })
                .collect();

            let checked: Vec<(String, bool)> = stream::iter(writers_to_check)
                .map(|(dev, wm)| async move {
                    if let Ok(Some(remote_cur)) = self.read_writer_cursor(&dev).await {
                        Ok::<(String, bool), StorageError>((dev, remote_cur.latest_wal <= wm))
                    } else {
                        Ok((dev, false))
                    }
                })
                .buffer_unordered(self.options.concurrency)
                .try_collect()
                .await?;

            for (dev, unchanged) in checked {
                if unchanged {
                    cursor_checked_unchanged.insert(dev);
                }
            }
        }

        // Select ONLY WAL segments strictly newer than each writer's watermark
        let mut wals_to_fetch: Vec<(String, String, String)> = Vec::new(); // (writer_id, filename, full_key)
        for (writer_id, mut wals) in writer_wals {
            wals.sort_by(|a, b| a.filename.cmp(&b.filename));
            let known_wm = updated_cursors.writer_cursors.get(&writer_id);

            // Fast skip when `cursor.json` matched AND no listed WAL exceeds watermark
            if cursor_checked_unchanged.contains(&writer_id) {
                let max_listed = wals.last().map(|w| w.filename.as_str());
                if max_listed.is_none_or(|m| known_wm.is_some_and(|wm| m <= wm.as_str())) {
                    continue;
                }
            }

            for wal in wals {
                if known_wm.is_some_and(|wm| wal.filename.as_str() <= wm.as_str()) {
                    continue;
                }
                let full_key = layout::wal_segment_key(&writer_id, &wal.filename)?;
                wals_to_fetch.push((writer_id.clone(), wal.filename, full_key));
            }
        }

        // Fetch and decode new WAL segments concurrently
        let fetched_wals: Vec<(String, String, HwalSegment)> = stream::iter(wals_to_fetch)
            .map(|(writer_id, filename, key)| async move {
                let seg = self.fetch_and_decode_wal(&key).await?;
                Ok::<(String, String, HwalSegment), StorageError>((writer_id, filename, seg))
            })
            .buffer_unordered(self.options.concurrency)
            .try_collect()
            .await?;

        for (writer_id, filename, seg) in fetched_wals {
            let entry = updated_cursors
                .writer_cursors
                .entry(writer_id.clone())
                .or_insert_with(|| filename.clone());
            if filename > *entry {
                *entry = filename;
            }
            let seg_writer = seg.writer_device_id;
            for ev in seg.events {
                if seen_event_ids.insert(ev.event_id) {
                    collected.push(PulledEventWithWriter {
                        writer_device_id: seg_writer.clone(),
                        event: ev,
                    });
                }
            }
        }

        collected.sort_by(|a, b| {
            a.event
                .hlc
                .cmp(&b.event.hlc)
                .then_with(|| a.event.event_id.cmp(&b.event.event_id))
        });

        Ok(DetailedPullBatch {
            events: collected,
            updated_cursors,
            has_more: false,
        })
    }

    /// Deterministic time-parameterized explicit GC (called by [`SyncCatalog::gc_explicit`] with
    /// `Utc::now()`). Strictly user-triggered; never runs during daily sync!
    pub async fn gc_explicit_at(
        &self,
        opts: GcOptions,
        now: DateTime<Utc>,
    ) -> StorageResult<GcReport> {
        self.ensure_vault_manifest(false).await?;

        let cutoff = now - ChronoDuration::days(i64::from(opts.grace_period_days));
        let latest_epoch = self.load_latest_valid_epoch().await?;
        let epoch_watermarks: BTreeMap<String, String> = latest_epoch
            .as_ref()
            .map(|(_, doc)| doc.writer_watermarks.clone())
            .unwrap_or_default();

        let writer_objects = self.store.list_prefix(WRITERS_PREFIX).await?;
        let mut wals_to_delete: Vec<(String, u64)> = Vec::new();
        let mut surviving_wal_keys: Vec<String> = Vec::new();
        let mut skipped_within_grace = 0usize;

        for meta in &writer_objects {
            let Some(parsed_wal) = layout::parse_wal_segment_key(&meta.key) else {
                continue;
            };
            let is_superseded = epoch_watermarks
                .get(&parsed_wal.writer_device_id)
                .is_some_and(|wm| parsed_wal.filename.as_str() <= wm.as_str());

            if is_superseded && opts.prune_old_wals {
                // Only delete if server-side `last_modified` is present, parseable, and older than
                // the safety grace window; conservatively treat missing/unparseable timestamps as
                // within the grace period (matching orphan chunk GC safety).
                let obj_time = parse_object_timestamp(meta);
                if obj_time.is_some_and(|ts| ts <= cutoff) {
                    wals_to_delete.push((meta.key.clone(), meta.size_bytes));
                    continue;
                }
                skipped_within_grace += 1;
            }

            surviving_wal_keys.push(meta.key.clone());
        }

        let mut chunks_to_delete: Vec<(String, u64)> = Vec::new();
        if opts.prune_orphan_chunks {
            let mut live_chunks: HashSet<ContentHash> = HashSet::new();

            if let Some((_, ref epoch_doc)) = latest_epoch {
                for ev in &epoch_doc.events {
                    if let HwalEventPayload::HeadAdvance { required_chunks, .. } = &ev.payload {
                        live_chunks.extend(required_chunks.iter().cloned());
                    }
                }
            }

            let surviving_segments: Vec<HwalSegment> = stream::iter(surviving_wal_keys)
                .map(|key| async move { self.fetch_and_decode_wal(&key).await })
                .buffer_unordered(self.options.concurrency)
                .try_collect()
                .await?;

            for seg in surviving_segments {
                for ev in seg.events {
                    if let HwalEventPayload::HeadAdvance { required_chunks, .. } = ev.payload {
                        live_chunks.extend(required_chunks);
                    }
                }
            }

            let chunk_objects = self.store.list_prefix(CHUNKS_PREFIX).await?;
            for meta in chunk_objects {
                let Some(chunk_hash) = layout::parse_chunk_key(&meta.key) else {
                    continue;
                };
                if live_chunks.contains(&chunk_hash) {
                    continue;
                }
                // Orphan chunk: only delete if strictly older than the safety grace window.
                let obj_time = parse_object_timestamp(&meta);
                if obj_time.is_some_and(|ts| ts <= cutoff) {
                    chunks_to_delete.push((meta.key, meta.size_bytes));
                } else {
                    skipped_within_grace += 1;
                }
            }
        }

        let wals_deleted = wals_to_delete.len();
        let chunks_deleted = chunks_to_delete.len();
        let bytes_reclaimed: u64 = wals_to_delete
            .iter()
            .chain(chunks_to_delete.iter())
            .map(|(_, sz)| *sz)
            .sum();

        if !opts.dry_run {
            let all_deletes: Vec<String> = wals_to_delete
                .into_iter()
                .chain(chunks_to_delete)
                .map(|(k, _)| k)
                .collect();

            stream::iter(all_deletes.clone())
                .map(|key| async move { self.store.delete(&key).await })
                .buffer_unordered(self.options.concurrency)
                .try_collect::<Vec<()>>()
                .await?;

            let mut known = self.known_remote_keys.write().await;
            for k in all_deletes {
                known.remove(&k);
            }
        }

        Ok(GcReport {
            dry_run: opts.dry_run,
            wals_deleted,
            chunks_deleted,
            bytes_reclaimed,
            skipped_within_grace,
        })
    }
}

#[async_trait::async_trait]
impl SyncCatalog for ModeACatalog {
    async fn push_events(&self, batch: PushBatch) -> StorageResult<PushAck> {
        Ok(self.push_events_detailed(batch).await?.ack)
    }

    async fn pull_events(&self, cursor: &SyncCursorSet) -> StorageResult<PullBatch> {
        let detailed = self.pull_events_detailed(cursor).await?;
        Ok(PullBatch {
            events: detailed.events.into_iter().map(|e| e.event).collect(),
            updated_cursors: detailed.updated_cursors,
            has_more: detailed.has_more,
        })
    }

    async fn fetch_pack(&self, pack_hash: &str) -> StorageResult<Vec<u8>> {
        self.ensure_vault_manifest(false).await?;
        let expected = ContentHash::parse(pack_hash)?;
        let key = layout::pack_key(&expected);
        let Some(payload) = self.store.get(&key).await? else {
            return Err(StorageError::NotFound { key });
        };
        let plain_wire = self.encryption.decode_cas_object(&payload.bytes).await?;
        // Verify HPACK1 pack integrity + every record's SHA-256!
        let _ = decode_hpack1(&plain_wire, Some(&expected))?;
        self.known_remote_keys.write().await.insert(key);
        Ok(plain_wire)
    }

    async fn fetch_chunks(&self, chunk_hashes: &[String]) -> StorageResult<Vec<(String, Vec<u8>)>> {
        self.ensure_vault_manifest(false).await?;
        let mut unique: Vec<ContentHash> = Vec::with_capacity(chunk_hashes.len());
        let mut seen: HashSet<ContentHash> = HashSet::with_capacity(chunk_hashes.len());
        for raw in chunk_hashes {
            let parsed = ContentHash::parse(raw)?;
            if seen.insert(parsed.clone()) {
                unique.push(parsed);
            }
        }

        let results: Vec<(String, String, Vec<u8>)> = stream::iter(unique)
            .map(|expected| async move {
                let key = layout::chunk_key(&expected);
                let Some(payload) = self.store.get(&key).await? else {
                    return Err(StorageError::NotFound { key });
                };
                let plain_wire = self.encryption.decode_cas_object(&payload.bytes).await?;
                let raw = decode_hchk1(&plain_wire)?;
                let actual = hash_chunk(&raw);
                if actual != expected {
                    return Err(StorageError::Core(CoreError::CasCorrupt {
                        expected: expected.to_string(),
                        actual: actual.to_string(),
                    }));
                }
                Ok((key, expected.to_string(), plain_wire))
            })
            .buffer_unordered(self.options.concurrency)
            .try_collect()
            .await?;

        let mut known = self.known_remote_keys.write().await;
        let mut out = Vec::with_capacity(results.len());
        for (key, hash_str, wire) in results {
            known.insert(key);
            out.push((hash_str, wire));
        }
        Ok(out)
    }

    async fn compact_explicit(&self, opts: CompactOptions) -> StorageResult<CompactReport> {
        self.ensure_vault_manifest(false).await?;

        let prev_epoch = self.load_latest_valid_epoch().await?;
        let prev_seq = prev_epoch.as_ref().map(|(m, _)| m.epoch_seq).unwrap_or(0);
        let mut watermarks: BTreeMap<String, String> = prev_epoch
            .as_ref()
            .map(|(_, doc)| doc.writer_watermarks.clone())
            .unwrap_or_default();

        // Collect all uncompacted WAL segments across all writers
        let writer_objects = self.store.list_prefix(WRITERS_PREFIX).await?;
        let mut uncompacted_wals: Vec<ParsedWalKey> = writer_objects
            .iter()
            .filter_map(|m| layout::parse_wal_segment_key(&m.key))
            .filter(|wal| {
                watermarks
                    .get(&wal.writer_device_id)
                    .is_none_or(|wm| wal.filename.as_str() > wm.as_str())
            })
            .collect();
        uncompacted_wals.sort_by(|a, b| {
            a.writer_device_id
                .cmp(&b.writer_device_id)
                .then_with(|| a.filename.cmp(&b.filename))
        });

        let wal_segments_compacted = uncompacted_wals.len();
        if wal_segments_compacted < opts.min_wal_segments {
            return Ok(CompactReport {
                dry_run: opts.dry_run,
                epoch_id: None,
                wal_segments_compacted: 0,
                events_compacted: 0,
                bytes_written: 0,
            });
        }

        let mut raw_events: Vec<PulledEventWithWriter> = Vec::new();
        if let Some((_, prev_doc)) = prev_epoch {
            for ev in prev_doc.events {
                let writer = prev_doc
                    .event_writers
                    .get(&ev.event_id)
                    .cloned()
                    .unwrap_or_else(|| infer_writer_from_event(&ev));
                raw_events.push(PulledEventWithWriter {
                    writer_device_id: writer,
                    event: ev,
                });
            }
        }

        let fetched_wals: Vec<(ParsedWalKey, HwalSegment)> = stream::iter(uncompacted_wals)
            .map(|parsed| async move {
                let key = layout::wal_segment_key(&parsed.writer_device_id, &parsed.filename)?;
                let seg = self.fetch_and_decode_wal(&key).await?;
                Ok::<(ParsedWalKey, HwalSegment), StorageError>((parsed, seg))
            })
            .buffer_unordered(self.options.concurrency)
            .try_collect()
            .await?;

        for (parsed, seg) in fetched_wals {
            let entry = watermarks
                .entry(parsed.writer_device_id.clone())
                .or_insert_with(|| parsed.filename.clone());
            if parsed.filename > *entry {
                *entry = parsed.filename;
            }
            let writer = seg.writer_device_id;
            for ev in seg.events {
                raw_events.push(PulledEventWithWriter {
                    writer_device_id: writer.clone(),
                    event: ev,
                });
            }
        }

        let compacted = compact_domain_events(raw_events);
        if compacted.is_empty() {
            return Ok(CompactReport {
                dry_run: opts.dry_run,
                epoch_id: None,
                wal_segments_compacted: 0,
                events_compacted: 0,
                bytes_written: 0,
            });
        }

        let hlc_max = compacted
            .iter()
            .map(|e| e.event.hlc)
            .max()
            .unwrap_or_else(|| Hlc::zero([0u8; 8]));

        let mut event_writers = BTreeMap::new();
        let mut events = Vec::with_capacity(compacted.len());
        for item in compacted {
            event_writers.insert(item.event.event_id, item.writer_device_id);
            events.push(item.event);
        }

        let next_seq = prev_seq.saturating_add(1);
        let epoch_doc = EpochDocument {
            format: HEPOCH_FORMAT_V1.to_string(),
            epoch_seq: next_seq,
            hlc_max,
            created_at: Utc::now().to_rfc3339(),
            writer_watermarks: watermarks,
            event_writers,
            events,
        };

        let raw_json = serde_json::to_vec(&epoch_doc)?;
        let encoded = self
            .encryption
            .encode_document(&raw_json, opts.zstd_level)
            .await?;
        let sha8 = sha256_hex(&encoded)[..8].to_string();
        let filename = layout::epoch_filename(next_seq, hlc_max, &sha8);
        let key = layout::epoch_key(&filename);
        let bytes_written = encoded.len() as u64;
        let events_compacted = epoch_doc.events.len();

        if !opts.dry_run {
            // Strictly append-only immutable epoch write; NEVER delete WAL segments here (ADR-7).
            self.store
                .put(
                    &key,
                    encoded,
                    PutOptions {
                        content_type: Some("application/octet-stream".to_string()),
                        if_none_match: false,
                        if_match: None,
                        metadata: BTreeMap::new(),
                    },
                )
                .await?;
        }

        Ok(CompactReport {
            dry_run: opts.dry_run,
            epoch_id: Some(filename),
            wal_segments_compacted,
            events_compacted,
            bytes_written,
        })
    }

    async fn gc_explicit(&self, opts: GcOptions) -> StorageResult<GcReport> {
        self.gc_explicit_at(opts, Utc::now()).await
    }
}

fn infer_writer_from_event(ev: &HwalEvent) -> String {
    match &ev.payload {
        HwalEventPayload::HeadAdvance { head_id, .. } => head_id
            .parts()
            .map(|(dev, _, _)| dev.to_string())
            .unwrap_or_else(|| "remote".to_string()),
        HwalEventPayload::SessionUpsert {
            origin_device_id, ..
        } => origin_device_id.clone(),
        _ => "remote".to_string(),
    }
}

fn parse_object_timestamp(meta: &ObjectMeta) -> Option<DateTime<Utc>> {
    let raw = meta.last_modified.as_deref()?.trim();
    if raw.is_empty() {
        return None;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(raw) {
        return Some(dt.with_timezone(&Utc));
    }
    if let Ok(dt) = DateTime::parse_from_rfc2822(raw) {
        return Some(dt.with_timezone(&Utc));
    }
    None
}

/// Losslessly compacts domain events for an `.hepoch` baseline:
/// - Deduplicates identical `event_id`s
/// - Coalesces `ProjectUpsert` per `project_id` (LWW name + OR-Set harnesses union)
/// - Coalesces `SessionUpsert` per `session_id` (LWW mutable fields)
/// - Coalesces `TagDelta` per `(session_id, tag)` (Add-Wins OR-Set)
/// - Preserves every `HeadAdvance` so all historical `.hpack` turn chains remain intact
fn compact_domain_events(mut input: Vec<PulledEventWithWriter>) -> Vec<PulledEventWithWriter> {
    input.sort_by(|a, b| {
        a.event
            .hlc
            .cmp(&b.event.hlc)
            .then_with(|| a.event.event_id.cmp(&b.event.event_id))
    });

    let mut seen_ids: HashSet<Uuid> = HashSet::with_capacity(input.len());
    let mut projects: HashMap<ProjectId, PulledEventWithWriter> = HashMap::new();
    let mut sessions: HashMap<SessionId, PulledEventWithWriter> = HashMap::new();
    let mut tags: HashMap<(SessionId, String), (Option<PulledEventWithWriter>, Option<PulledEventWithWriter>)> =
        HashMap::new();
    let mut head_advances: Vec<PulledEventWithWriter> = Vec::new();

    for item in input {
        if !seen_ids.insert(item.event.event_id) {
            continue;
        }
        match &item.event.payload {
            HwalEventPayload::ProjectUpsert {
                project_id,
                org_id,
                name,
                project_kind,
                git_root_commit,
                git_remote_url,
                harnesses,
                created_at,
            } => {
                if let Some(existing) = projects.get_mut(project_id) {
                    if let HwalEventPayload::ProjectUpsert {
                        name: ref mut ex_name,
                        project_kind: ref mut ex_kind,
                        git_root_commit: ref mut ex_root,
                        git_remote_url: ref mut ex_remote,
                        harnesses: ref mut ex_harnesses,
                        created_at: ref mut ex_created,
                        ..
                    } = existing.event.payload
                    {
                        if item.event.hlc >= existing.event.hlc {
                            *ex_name = name.clone();
                            existing.event.hlc = item.event.hlc;
                            existing.event.event_id = item.event.event_id;
                            existing.writer_device_id = item.writer_device_id.clone();
                        }
                        if *project_kind == ProjectKind::Git {
                            *ex_kind = ProjectKind::Git;
                        }
                        if ex_root.is_none() {
                            *ex_root = git_root_commit.clone();
                        }
                        if ex_remote.is_none() {
                            *ex_remote = git_remote_url.clone();
                        }
                        if created_at < ex_created {
                            *ex_created = created_at.clone();
                        }
                        let mut union: BTreeSet<HarnessId> = ex_harnesses.iter().copied().collect();
                        union.extend(harnesses.iter().copied());
                        *ex_harnesses = union.into_iter().collect();
                    }
                    let _ = org_id;
                } else {
                    projects.insert(project_id.clone(), item);
                }
            }

            HwalEventPayload::SessionUpsert {
                session_id,
                display_slug,
                title,
                origin_conversation_id,
                visibility,
                archived,
                created_at,
                ..
            } => {
                if let Some(existing) = sessions.get_mut(session_id) {
                    if let HwalEventPayload::SessionUpsert {
                        display_slug: ref mut ex_slug,
                        title: ref mut ex_title,
                        origin_conversation_id: ref mut ex_conv,
                        visibility: ref mut ex_vis,
                        archived: ref mut ex_arch,
                        created_at: ref mut ex_created,
                        ..
                    } = existing.event.payload
                    {
                        if item.event.hlc >= existing.event.hlc {
                            *ex_slug = display_slug.clone();
                            *ex_title = title.clone();
                            *ex_vis = *visibility;
                            *ex_arch = *archived;
                            existing.event.hlc = item.event.hlc;
                            existing.event.event_id = item.event.event_id;
                            existing.writer_device_id = item.writer_device_id.clone();
                        }
                        if ex_conv.is_none() {
                            *ex_conv = origin_conversation_id.clone();
                        }
                        if created_at < ex_created {
                            *ex_created = created_at.clone();
                        }
                    }
                } else {
                    sessions.insert(*session_id, item);
                }
            }

            HwalEventPayload::TagDelta { session_id, tag, op } => {
                let entry = tags.entry((*session_id, tag.clone())).or_insert((None, None));
                match op {
                    TagOp::Add => {
                        if entry
                            .0
                            .as_ref()
                            .is_none_or(|prev| item.event.hlc >= prev.event.hlc)
                        {
                            entry.0 = Some(item);
                        }
                    }
                    TagOp::Remove => {
                        if entry
                            .1
                            .as_ref()
                            .is_none_or(|prev| item.event.hlc >= prev.event.hlc)
                        {
                            entry.1 = Some(item);
                        }
                    }
                }
            }

            HwalEventPayload::HeadAdvance { .. } => {
                head_advances.push(item);
            }
        }
    }

    let mut out = Vec::with_capacity(
        projects.len() + sessions.len() + head_advances.len() + tags.len(),
    );
    out.extend(projects.into_values());
    out.extend(sessions.into_values());
    out.extend(head_advances);
    for (add_opt, rem_opt) in tags.into_values() {
        match (add_opt, rem_opt) {
            (Some(add), Some(rem)) => {
                if add.event.hlc >= rem.event.hlc {
                    out.push(add);
                } else {
                    out.push(rem);
                }
            }
            (Some(add), None) => out.push(add),
            (None, Some(rem)) => out.push(rem),
            (None, None) => {}
        }
    }

    out.sort_by(|a, b| {
        a.event
            .hlc
            .cmp(&b.event.hlc)
            .then_with(|| a.event.event_id.cmp(&b.event.event_id))
    });
    out
}
