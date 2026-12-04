//! Per-Writer WAL (`HWAL1`) serialization, validation, outbox draining, and idempotent replay
//! (`PHASE1_SPEC.md` §4.4).
//!
//! Remote `HWAL1` segments carry strictly the 4 idempotent domain event kinds:
//! - `project_upsert`
//! - `session_upsert`
//! - `head_advance`
//! - `tag_delta`
//!
//! Local-only `pack_ready` outbox entries never leave the device in `HWAL1` segments.

use crate::db::{LocalChunkRecord, OutboxEventRecord, V2Database};
use crate::disagg::{rehydrate_turn_content, TURN_BLOB_TOKEN_PREFIX};
use crate::error::{CoreError, CoreResult};
use crate::hlc::{current_wall_ms, Hlc, HlcClock, HlcDriftWarning};
use crate::ingest::summarize_native_mirror_state;
use crate::model::{
    HeadStatus, HumaEvent, Project, Session, SessionHead, SnapshotObject, TurnObject,
};
use crate::traits::{CasStore, PackEntryKind};
use chrono::Utc;
use std::collections::{BTreeMap, HashSet};
use uuid::Uuid;

pub use crate::model::{HwalEvent, HwalEventPayload, HwalSegment, TagOp, HWAL_FORMAT_V1};

/// Spec-aligned alias for [`HwalSegment`].
pub type Hwal1Segment = HwalSegment;

/// Result of draining pending outbox entries into a single `HWAL1` segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DrainedHwalBatch {
    pub segment: HwalSegment,
    pub outbox_event_ids: Vec<Uuid>,
}

/// Summary of idempotently applying an `HWAL1` segment into a local [`V2Database`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HwalApplyReport {
    pub events_processed: usize,
    pub projects_upserted: usize,
    pub sessions_upserted: usize,
    pub heads_advanced: usize,
    pub tags_applied: usize,
    pub turns_indexed_from_packs: usize,
    pub snapshots_indexed_from_packs: usize,
    pub drift_warnings: Vec<HlcDriftWarning>,
    pub emitted_events: Vec<HumaEvent>,
}

// ---------------------------------------------------------------------------
// Validation & Wire Serialization
// ---------------------------------------------------------------------------

/// Validates an [`HwalSegment`] against all `PHASE1_SPEC.md` §4.4 invariants.
pub fn validate_hwal_segment(segment: &HwalSegment) -> CoreResult<()> {
    if segment.format != HWAL_FORMAT_V1 {
        return Err(CoreError::Serialization(format!(
            "unsupported HWAL format '{}': expected '{HWAL_FORMAT_V1}'",
            segment.format
        )));
    }
    if segment.writer_device_id.trim().is_empty() {
        return Err(CoreError::Serialization(
            "HWAL1 segment writerDeviceId must not be empty".to_string(),
        ));
    }
    if segment.events.is_empty() {
        return Err(CoreError::Serialization(
            "HWAL1 segment must contain at least one event".to_string(),
        ));
    }
    if segment.hlc_min > segment.hlc_max {
        return Err(CoreError::Serialization(format!(
            "HWAL1 hlcMin ({}) exceeds hlcMax ({})",
            segment.hlc_min, segment.hlc_max
        )));
    }

    let mut seen_ids = HashSet::with_capacity(segment.events.len());
    let mut actual_min: Option<Hlc> = None;
    let mut actual_max: Option<Hlc> = None;

    for ev in &segment.events {
        if !seen_ids.insert(ev.event_id) {
            return Err(CoreError::Serialization(format!(
                "duplicate eventId '{}' in HWAL1 segment",
                ev.event_id
            )));
        }
        actual_min = Some(match actual_min {
            Some(cur) => cur.min(ev.hlc),
            None => ev.hlc,
        });
        actual_max = Some(match actual_max {
            Some(cur) => cur.max(ev.hlc),
            None => ev.hlc,
        });

        match &ev.payload {
            HwalEventPayload::ProjectUpsert { name, .. } => {
                if name.trim().is_empty() {
                    return Err(CoreError::Serialization(format!(
                        "project_upsert event '{}' has empty project name",
                        ev.event_id
                    )));
                }
            }
            HwalEventPayload::SessionUpsert {
                origin_device_id, ..
            } => {
                if origin_device_id.trim().is_empty() {
                    return Err(CoreError::Serialization(format!(
                        "session_upsert event '{}' has empty originDeviceId",
                        ev.event_id
                    )));
                }
            }
            HwalEventPayload::HeadAdvance { .. } => {}
            HwalEventPayload::TagDelta { tag, .. } => {
                if tag.trim().is_empty() {
                    return Err(CoreError::Serialization(format!(
                        "tag_delta event '{}' has empty tag",
                        ev.event_id
                    )));
                }
            }
        }
    }

    if actual_min != Some(segment.hlc_min) || actual_max != Some(segment.hlc_max) {
        return Err(CoreError::Serialization(format!(
            "HWAL1 header HLC bounds [{}, {}] do not match event bounds [{:?}, {:?}]",
            segment.hlc_min, segment.hlc_max, actual_min, actual_max
        )));
    }

    for loc in &segment.object_locations {
        if loc.object_kind.trim().is_empty()
            || loc.object_hash.trim().is_empty()
            || loc.packfile_key.trim().is_empty()
        {
            return Err(CoreError::Serialization(
                "HWAL1 objectLocations entries must have non-empty objectKind, objectHash, and packfileKey"
                    .to_string(),
            ));
        }
    }

    Ok(())
}

/// Validates and serializes an [`HwalSegment`] into UTF-8 JSON bytes.
pub fn serialize_hwal_segment(segment: &HwalSegment) -> CoreResult<Vec<u8>> {
    validate_hwal_segment(segment)?;
    serde_json::to_vec(segment).map_err(CoreError::from)
}

/// Deserializes and validates an [`HwalSegment`] from UTF-8 JSON bytes.
pub fn deserialize_hwal_segment(bytes: &[u8]) -> CoreResult<HwalSegment> {
    let segment: HwalSegment = serde_json::from_slice(bytes)?;
    validate_hwal_segment(&segment)?;
    Ok(segment)
}

// ---------------------------------------------------------------------------
// Outbox <-> HWAL1 Bridging & Draining
// ---------------------------------------------------------------------------

/// Converts an [`HwalEvent`] into an [`OutboxEventRecord`] ready for `outbox_events` insertion.
pub fn hwal_event_to_outbox_record(
    event: &HwalEvent,
    created_at: impl Into<String>,
) -> CoreResult<OutboxEventRecord> {
    let (session_id, head_id, pack_hash) = match &event.payload {
        HwalEventPayload::ProjectUpsert { .. } => (None, None, None),
        HwalEventPayload::SessionUpsert { session_id, .. } => (Some(*session_id), None, None),
        HwalEventPayload::HeadAdvance {
            session_id,
            head_id,
            pack_hash,
            ..
        } => (
            Some(*session_id),
            Some(head_id.clone()),
            Some(pack_hash.clone()),
        ),
        HwalEventPayload::TagDelta { session_id, .. } => (Some(*session_id), None, None),
    };

    Ok(OutboxEventRecord {
        event_id: event.event_id,
        event_type: event.event_type().to_string(),
        session_id,
        head_id,
        pack_hash,
        payload_json: serde_json::to_string(&event.payload)?,
        hlc: event.hlc,
        uploaded_mask: BTreeMap::new(),
        created_at: created_at.into(),
    })
}

/// Parses an [`OutboxEventRecord`] into an [`HwalEvent`]. Returns `Ok(None)` for local-only
/// `pack_ready` rows, which must never be emitted into remote `HWAL1` segments.
pub fn outbox_record_to_hwal_event(record: &OutboxEventRecord) -> CoreResult<Option<HwalEvent>> {
    if record.event_type == "pack_ready" {
        return Ok(None);
    }
    let payload: HwalEventPayload = serde_json::from_str(&record.payload_json)?;
    let event = HwalEvent {
        event_id: record.event_id,
        hlc: record.hlc,
        payload,
    };
    if event.event_type() != record.event_type {
        return Err(CoreError::Serialization(format!(
            "outbox event '{}' type mismatch: column='{}', payload='{}'",
            record.event_id,
            record.event_type,
            event.event_type()
        )));
    }
    Ok(Some(event))
}

/// Drains up to `limit` pending remote domain events for `remote_name` from `outbox_events`
/// into a validated [`HwalSegment`] (excluding local-only `pack_ready` rows).
///
/// Does NOT mark events as uploaded until the caller confirms remote persistence via
/// [`V2Database::mark_outbox_events_uploaded`].
pub fn drain_outbox_to_hwal(
    db: &V2Database,
    writer_device_id: &str,
    remote_name: &str,
    limit: usize,
) -> CoreResult<Option<DrainedHwalBatch>> {
    let pending = db.list_pending_outbox_events(remote_name, false, limit)?;
    if pending.is_empty() {
        return Ok(None);
    }

    let mut events = Vec::with_capacity(pending.len());
    let mut outbox_event_ids = Vec::with_capacity(pending.len());

    for record in pending {
        if let Some(ev) = outbox_record_to_hwal_event(&record)? {
            outbox_event_ids.push(record.event_id);
            events.push(ev);
        }
    }

    if events.is_empty() {
        return Ok(None);
    }

    events.sort_by(|a, b| a.hlc.cmp(&b.hlc).then_with(|| a.event_id.cmp(&b.event_id)));
    let segment = HwalSegment::new(writer_device_id, events)?;
    validate_hwal_segment(&segment)?;

    Ok(Some(DrainedHwalBatch {
        segment,
        outbox_event_ids,
    }))
}

/// Convenience helper that drains pending outbox events into an `HWAL1` segment and marks them
/// uploaded for `remote_name` in one step.
pub fn drain_and_mark_outbox_to_hwal(
    db: &V2Database,
    writer_device_id: &str,
    remote_name: &str,
    limit: usize,
) -> CoreResult<Option<DrainedHwalBatch>> {
    let Some(batch) = drain_outbox_to_hwal(db, writer_device_id, remote_name, limit)? else {
        return Ok(None);
    };
    let uploaded_at = Utc::now().to_rfc3339();
    db.mark_outbox_events_uploaded(&batch.outbox_event_ids, remote_name, &uploaded_at)?;
    Ok(Some(batch))
}

// ---------------------------------------------------------------------------
// Idempotent HWAL1 Replay (HLC-LWW + ±5m Skew Guard + OR-Set + Multi-Head)
// ---------------------------------------------------------------------------

/// Idempotently applies a remote [`HwalSegment`] into `db`, advancing `clock` while enforcing
/// the ±5-minute clock-skew guard (`PHASE1_SPEC.md` §2.2 & §4.4).
///
/// Metadata-only replay (lazy hydration): records unknown `required_chunks` in `local_chunks`
/// with `cached_locally = false` and never overwrites local heads or `local_head_bindings`.
pub fn apply_hwal_segment(
    db: &V2Database,
    segment: &HwalSegment,
    clock: &HlcClock,
) -> CoreResult<HwalApplyReport> {
    apply_hwal_segment_with_cas_at(db, segment, clock, None, current_wall_ms())
}

/// Idempotently applies an [`HwalSegment`] into `db`, optionally hydrating turns and snapshots
/// from any `.hpack` batches present in `cas`.
pub fn apply_hwal_segment_with_cas(
    db: &V2Database,
    segment: &HwalSegment,
    clock: &HlcClock,
    cas: Option<&dyn CasStore>,
) -> CoreResult<HwalApplyReport> {
    apply_hwal_segment_with_cas_at(db, segment, clock, cas, current_wall_ms())
}

/// Deterministic wall-clock variant of [`apply_hwal_segment_with_cas`] for testing ±5-minute
/// clock-skew clamping and LWW conflict resolution.
pub fn apply_hwal_segment_with_cas_at(
    db: &V2Database,
    segment: &HwalSegment,
    clock: &HlcClock,
    cas: Option<&dyn CasStore>,
    local_wall_ms: u64,
) -> CoreResult<HwalApplyReport> {
    validate_hwal_segment(segment)?;

    let mut report = HwalApplyReport::default();
    let now_iso = Utc::now().to_rfc3339();

    // Pre-decode any referenced packs before acquiring the SQLite IMMEDIATE write lock.
    let mut decoded_packs: BTreeMap<String, (Vec<TurnObject>, Vec<SnapshotObject>)> =
        BTreeMap::new();
    if let Some(store) = cas {
        for ev in &segment.events {
            if let HwalEventPayload::HeadAdvance { pack_hash, .. } = &ev.payload {
                let key = pack_hash.as_str().to_string();
                if decoded_packs.contains_key(&key) {
                    continue;
                }
                if let Some(entries) = store.read_pack(&key)? {
                    let mut turns = Vec::new();
                    let mut snapshots = Vec::new();
                    for entry in entries {
                        match entry.kind {
                            PackEntryKind::TurnObject => {
                                let mut turn: TurnObject = serde_json::from_slice(&entry.payload)?;
                                if turn.pack_hash.is_none() {
                                    turn.pack_hash = Some(pack_hash.clone());
                                }
                                if turn.content.contains(TURN_BLOB_TOKEN_PREFIX) {
                                    let (restored, _all_present) =
                                        rehydrate_turn_content(&turn.content, store)?;
                                    turn.content = restored;
                                }
                                turns.push(turn);
                            }
                            PackEntryKind::SnapshotObject => {
                                let mut snap: SnapshotObject =
                                    serde_json::from_slice(&entry.payload)?;
                                if snap.pack_hash.is_none() {
                                    snap.pack_hash = Some(pack_hash.clone());
                                }
                                snapshots.push(snap);
                            }
                            PackEntryKind::SynthesizeNote => {}
                        }
                    }
                    decoded_packs.insert(key, (turns, snapshots));
                }
            }
        }
    }

    // Apply all events atomically inside one SQLite IMMEDIATE transaction, ordered stably by
    // FK dependency tier (ProjectUpsert -> SessionUpsert -> HeadAdvance -> TagDelta) so valid
    // segments whose project/session timestamps differ (e.g. v1->v2 migration batches) never
    // trip SQLite foreign-key constraints.
    let mut ordered_events: Vec<&HwalEvent> = segment.events.iter().collect();
    ordered_events.sort_by_key(|ev| match &ev.payload {
        HwalEventPayload::ProjectUpsert { .. } => 0u8,
        HwalEventPayload::SessionUpsert { .. } => 1u8,
        HwalEventPayload::HeadAdvance { .. } => 2u8,
        HwalEventPayload::TagDelta { .. } => 3u8,
    });

    db.with_immediate_tx(|tx| {
        for ev in &ordered_events {
            let recv = clock.receive_at(ev.hlc, local_wall_ms);
            let (effective_hlc, is_future_skewed) = if let Some(warn) = recv.drift_warning {
                report
                    .emitted_events
                    .push(HumaEvent::ClockSkewDetected {
                        warning: warn.clone(),
                    });
                let (clamped, future_skew) = if warn.drift_ms > 0 {
                    // Clamp future-drifted clock to local_wall + MAX_DRIFT_MS and prevent
                    // repeated replays of a future-skewed event from hijacking existing LWW fields.
                    (Hlc::new(warn.clamped_physical_ms, 0, ev.hlc.node_id)?, true)
                } else {
                    (ev.hlc, false)
                };
                report.drift_warnings.push(warn);
                (clamped, future_skew)
            } else {
                (ev.hlc, false)
            };

            match &ev.payload {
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
                    let exists = tx.get_project(project_id)?.is_some();
                    let lww_hlc = if is_future_skewed && exists {
                        Hlc::zero(ev.hlc.node_id)
                    } else {
                        effective_hlc
                    };
                    let proj = Project {
                        project_id: project_id.clone(),
                        org_id: org_id.clone(),
                        name: name.clone(),
                        name_hlc: lww_hlc,
                        kind: *project_kind,
                        git_root_commit: git_root_commit.clone(),
                        git_remote_url: git_remote_url.clone(),
                        harnesses: harnesses.clone(),
                        created_at: created_at.clone(),
                        updated_hlc: lww_hlc,
                    };
                    tx.upsert_project(&proj)?;
                    report.projects_upserted += 1;
                }

                HwalEventPayload::SessionUpsert {
                    project_id,
                    session_id,
                    display_slug,
                    title,
                    origin_harness,
                    origin_conversation_id,
                    origin_device_id,
                    visibility,
                    archived,
                    created_at,
                } => {
                    let exists = tx.get_session(*session_id)?.is_some();
                    let lww_hlc = if is_future_skewed && exists {
                        Hlc::zero(ev.hlc.node_id)
                    } else {
                        effective_hlc
                    };
                    let session = Session {
                        session_id: *session_id,
                        org_id: tx
                            .get_project(project_id)?
                            .map(|p| p.org_id)
                            .unwrap_or_default(),
                        project_id: project_id.clone(),
                        display_slug: display_slug.clone(),
                        title: title.clone(),
                        title_hlc: lww_hlc,
                        origin_harness: *origin_harness,
                        origin_conversation_id: origin_conversation_id.clone(),
                        origin_device_id: origin_device_id.clone(),
                        visibility: *visibility,
                        visibility_hlc: lww_hlc,
                        archived: *archived,
                        archived_hlc: lww_hlc,
                        created_at: created_at.clone(),
                        updated_hlc: lww_hlc,
                    };
                    tx.upsert_session(&session)?;
                    report.sessions_upserted += 1;
                }

                HwalEventPayload::HeadAdvance {
                    project_id: _,
                    session_id,
                    head_id,
                    harness,
                    source_conversation_id,
                    snapshot_hash,
                    tip_turn_hash,
                    pack_hash,
                    required_chunks,
                    turn_blob_chunks,
                    forked_from,
                } => {
                    let mut last_turn_at_from_pack: Option<String> = None;
                    let mut matched_snapshot: Option<SnapshotObject> = None;

                    if let Some((turns, snapshots)) = decoded_packs.get(pack_hash.as_str()) {
                        for turn in turns {
                            if tx.insert_turn(turn)? {
                                report.turns_indexed_from_packs += 1;
                            }
                            if tip_turn_hash.as_ref() == Some(&turn.turn_hash) {
                                last_turn_at_from_pack = Some(turn.created_at.clone());
                            }
                        }
                        for snap in snapshots {
                            if tx.insert_snapshot(snap)? {
                                report.snapshots_indexed_from_packs += 1;
                            }
                            if &snap.snapshot_hash == snapshot_hash {
                                matched_snapshot = Some(snap.clone());
                            }
                        }
                    }

                    // Track chunk presence in `local_chunks` without downgrading already-cached chunks
                    // (covering both `required_chunks` and disaggregated `turn_blob_chunks`).
                    let mut seen_chunks = HashSet::with_capacity(
                        required_chunks.len() + turn_blob_chunks.len(),
                    );
                    for chunk_hash in required_chunks.iter().chain(turn_blob_chunks.iter()) {
                        if !seen_chunks.insert(chunk_hash) {
                            continue;
                        }
                        let cached_locally = cas
                            .map(|store| store.has_chunk(chunk_hash.as_str()))
                            .unwrap_or(false);
                        tx.upsert_local_chunk(&LocalChunkRecord {
                            chunk_hash: chunk_hash.clone(),
                            raw_bytes: 0,
                            wire_bytes: 0,
                            cached_locally,
                            last_accessed_at: now_iso.clone(),
                            created_at: now_iso.clone(),
                        })?;
                    }

                    let existing_head = tx.get_head(*session_id, head_id)?;
                    let should_advance_pointers = existing_head
                        .as_ref()
                        .is_none_or(|h| effective_hlc >= h.updated_hlc);

                    if should_advance_pointers {
                        let existing_snap = matched_snapshot
                            .or_else(|| tx.get_snapshot(snapshot_hash).ok().flatten());

                        let (
                            artifact_count,
                            has_native_mirror,
                            native_mirror_redacted,
                            native_mirror_hydrated,
                            snap_created_at,
                        ) = if let Some(ref snap) = existing_snap {
                            let summary = summarize_native_mirror_state(&snap.artifacts, cas);
                            (
                                snap.artifacts.len() as u64,
                                summary.has_native_mirror,
                                summary.native_mirror_redacted,
                                summary.native_mirror_hydrated,
                                Some(snap.created_at.clone()),
                            )
                        } else {
                            let prev = existing_head.as_ref();
                            let prev_has_mirror = prev.map(|h| h.has_native_mirror).unwrap_or(false);
                            let all_req_local = prev_has_mirror
                                && !required_chunks.is_empty()
                                && cas
                                    .map(|store| {
                                        required_chunks
                                            .iter()
                                            .all(|c| store.has_chunk(c.as_str()))
                                    })
                                    .unwrap_or(false);
                            (
                                prev.map(|h| h.artifact_count).unwrap_or(0),
                                prev_has_mirror,
                                prev.map(|h| h.native_mirror_redacted).unwrap_or(false),
                                all_req_local,
                                None,
                            )
                        };

                        let new_tip = tip_turn_hash
                            .clone()
                            .or_else(|| existing_head.as_ref().and_then(|h| h.tip_turn_hash.clone()));

                        let initial_head = SessionHead {
                            session_id: *session_id,
                            head_id: head_id.clone(),
                            owner_device_id: segment.writer_device_id.clone(),
                            owner_actor_id: existing_head
                                .as_ref()
                                .and_then(|h| h.owner_actor_id.clone()),
                            harness: *harness,
                            source_conversation_id: source_conversation_id.clone().or_else(|| {
                                existing_head
                                    .as_ref()
                                    .and_then(|h| h.source_conversation_id.clone())
                            }),
                            head_snapshot_hash: Some(snapshot_hash.clone()),
                            tip_turn_hash: new_tip.clone(),
                            forked_from: forked_from.clone().or_else(|| {
                                existing_head.as_ref().and_then(|h| h.forked_from.clone())
                            }),
                            status: existing_head
                                .as_ref()
                                .map(|h| h.status)
                                .unwrap_or(HeadStatus::Active),
                            turn_count: existing_head.as_ref().map(|h| h.turn_count).unwrap_or(0),
                            artifact_count,
                            has_native_mirror,
                            native_mirror_hydrated,
                            native_mirror_redacted,
                            last_turn_at: last_turn_at_from_pack
                                .or(snap_created_at)
                                .or_else(|| existing_head.as_ref().and_then(|h| h.last_turn_at.clone())),
                            updated_hlc: effective_hlc,
                        };

                        tx.upsert_head(&initial_head)?;

                        // Recompute exact causal turn count along this head's ancestry if turns were indexed.
                        if new_tip.is_some() {
                            let ancestors = tx.get_head_ancestor_step_set(*session_id, head_id)?;
                            if ancestors.chain_len > initial_head.turn_count {
                                let mut updated_head = initial_head;
                                updated_head.turn_count = ancestors.chain_len;
                                tx.upsert_head(&updated_head)?;
                            }
                        }

                        report.heads_advanced += 1;
                    }
                }

                HwalEventPayload::TagDelta {
                    session_id,
                    tag,
                    op,
                } => {
                    match op {
                        TagOp::Add => tx.add_session_tag(*session_id, tag, effective_hlc)?,
                        TagOp::Remove => tx.remove_session_tag(*session_id, tag, effective_hlc)?,
                    }
                    report.tags_applied += 1;
                }
            }

            report.events_processed += 1;
        }

        Ok(())
    })?;

    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hash::sha256_bytes;
    use crate::hlc::MAX_DRIFT_MS;
    use crate::ids::{ContentHash, HarnessId, HeadId, OrgId, ProjectId, SessionId};
    use crate::model::{ProjectKind, SessionVisibility};

    #[test]
    fn validates_and_round_trips_hwal1_and_clamps_rogue_future_clock() {
        let db = V2Database::open_in_memory().unwrap();
        let local_clock = HlcClock::for_device("pc-local");
        let rogue_node = Hlc::node_id_from_device("pc-rogue");
        let good_node = Hlc::node_id_from_device("pc-good");

        let now_ms = 1_733_200_000_000u64;
        let project_id = ProjectId::new("git-abcdef0123456789").unwrap();
        let session_id = SessionId::deterministic_v7(
            now_ms,
            &project_id,
            HarnessId::Antigravity,
            "conv-wal-test",
        );
        let head_id = HeadId::new("pc-rogue", HarnessId::Antigravity, "main");

        // Rogue machine claims wall clock is 1 hour in the future!
        let rogue_future_hlc = Hlc::new(now_ms + 3_600_000, 5, rogue_node).unwrap();
        let seg = HwalSegment::new(
            "pc-rogue",
            vec![
                HwalEvent {
                    event_id: Uuid::now_v7(),
                    hlc: rogue_future_hlc,
                    payload: HwalEventPayload::ProjectUpsert {
                        project_id: project_id.clone(),
                        org_id: OrgId::local(),
                        name: "Rogue Title".to_string(),
                        project_kind: ProjectKind::Git,
                        git_root_commit: None,
                        git_remote_url: None,
                        harnesses: vec![HarnessId::Antigravity],
                        created_at: "2026-12-03T10:00:00Z".to_string(),
                    },
                },
                HwalEvent {
                    event_id: Uuid::now_v7(),
                    hlc: rogue_future_hlc,
                    payload: HwalEventPayload::SessionUpsert {
                        project_id: project_id.clone(),
                        session_id,
                        display_slug: "rogue".to_string(),
                        title: "Rogue Session Title".to_string(),
                        origin_harness: HarnessId::Antigravity,
                        origin_conversation_id: Some("conv-wal-test".to_string()),
                        origin_device_id: "pc-rogue".to_string(),
                        visibility: SessionVisibility::Private,
                        archived: false,
                        created_at: "2026-12-03T10:00:00Z".to_string(),
                    },
                },
                HwalEvent {
                    event_id: Uuid::now_v7(),
                    hlc: rogue_future_hlc,
                    payload: HwalEventPayload::HeadAdvance {
                        project_id: project_id.clone(),
                        session_id,
                        head_id: head_id.clone(),
                        harness: HarnessId::Antigravity,
                        source_conversation_id: Some("conv-wal-test".to_string()),
                        snapshot_hash: ContentHash::from_bytes(sha256_bytes(b"snap")),
                        tip_turn_hash: None,
                        pack_hash: ContentHash::from_bytes(sha256_bytes(b"pack")),
                        required_chunks: vec![],
                        turn_blob_chunks: vec![],
                        forked_from: None,
                    },
                },
                HwalEvent {
                    event_id: Uuid::now_v7(),
                    hlc: rogue_future_hlc,
                    payload: HwalEventPayload::TagDelta {
                        session_id,
                        tag: "synced".to_string(),
                        op: TagOp::Add,
                    },
                },
            ],
        )
        .unwrap();

        let wire = serialize_hwal_segment(&seg).unwrap();
        let parsed = deserialize_hwal_segment(&wire).unwrap();
        assert_eq!(parsed, seg);

        let report =
            apply_hwal_segment_with_cas_at(&db, &parsed, &local_clock, None, now_ms).unwrap();
        assert_eq!(report.events_processed, 4);
        assert_eq!(report.drift_warnings.len(), 4);

        // Stored project name_hlc MUST be clamped to now_ms + MAX_DRIFT_MS, NOT +1 hour!
        let proj = db.get_project(&project_id).unwrap().unwrap();
        assert_eq!(proj.name_hlc.physical_ms, now_ms + MAX_DRIFT_MS);
        assert_eq!(
            db.list_active_session_tags(session_id).unwrap(),
            vec!["synced"]
        );

        // 6 minutes later, an honest machine can cleanly win LWW over the clamped rogue update!
        let honest_time = now_ms + MAX_DRIFT_MS + 60_000;
        let honest_hlc = Hlc::new(honest_time, 1, good_node).unwrap();
        let seg2 = HwalSegment::new(
            "pc-good",
            vec![HwalEvent {
                event_id: Uuid::now_v7(),
                hlc: honest_hlc,
                payload: HwalEventPayload::ProjectUpsert {
                    project_id: project_id.clone(),
                    org_id: OrgId::local(),
                    name: "Honest Title".to_string(),
                    project_kind: ProjectKind::Git,
                    git_root_commit: None,
                    git_remote_url: None,
                    harnesses: vec![HarnessId::ClaudeCode],
                    created_at: "2026-12-03T10:00:00Z".to_string(),
                },
            }],
        )
        .unwrap();
        apply_hwal_segment_with_cas_at(&db, &seg2, &local_clock, None, honest_time).unwrap();

        let proj2 = db.get_project(&project_id).unwrap().unwrap();
        assert_eq!(proj2.name, "Honest Title");
        assert_eq!(
            proj2.harnesses,
            vec![HarnessId::Antigravity, HarnessId::ClaudeCode]
        );

        // Replaying seg again is 100% idempotent and cannot overwrite Honest Title
        apply_hwal_segment_with_cas_at(&db, &parsed, &local_clock, None, honest_time).unwrap();
        let proj3 = db.get_project(&project_id).unwrap().unwrap();
        assert_eq!(proj3.name, "Honest Title");
    }
}
