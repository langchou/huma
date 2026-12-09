//! Zero-duplication delta exporter reading directly from local [`V2Database`] + [`LocalCasStore`].

use crate::tailscale::protocol::{PeerDeltaResponse, PEER_PROTOCOL_VERSION};
use crate::StorageResult;
use huma_core::cas::{CasStore, LocalCasStore};
use huma_core::db::V2Database;
use huma_core::disagg::extract_turn_blob_hashes;
use huma_core::hlc::Hlc;
use huma_core::ids::{ContentHash, ProjectId, SessionId};
use huma_core::model::{ArtifactKind, HwalEvent, HwalEventPayload, Project, Session, TagOp};
use std::collections::{BTreeSet, HashMap, HashSet};
use uuid::Uuid;

fn deterministic_event_id(namespace_key: &str) -> Uuid {
    Uuid::new_v5(&Uuid::NAMESPACE_OID, namespace_key.as_bytes())
}

/// Exports all vault records strictly newer than `after_hlc` (or the entire local vault when
/// `after_hlc` is `None`) into FK-safe, idempotent [`HwalEvent`] entries plus the exact referenced
/// CAS pack and chunk hashes.
///
/// Serves straight from `V2Database` + `LocalCasStore` with zero duplicate vault copies on disk.
pub fn export_peer_delta(
    db: &V2Database,
    cas: &LocalCasStore,
    local_device_id: &str,
    after_hlc: Option<Hlc>,
) -> StorageResult<PeerDeltaResponse> {
    let all_projects = db.list_projects(None)?;
    let projects_by_id: HashMap<ProjectId, Project> = all_projects
        .iter()
        .cloned()
        .map(|p| (p.project_id.clone(), p))
        .collect();

    let all_sessions = db.list_all_sessions_raw()?;
    let sessions_by_id: HashMap<SessionId, Session> = all_sessions
        .iter()
        .cloned()
        .map(|s| (s.session_id, s))
        .collect();

    let all_heads_grouped = db.list_all_heads_grouped()?;
    let all_tag_records = db.list_all_session_tag_records()?;

    let mut events: Vec<HwalEvent> = Vec::new();
    let mut emitted_projects: HashSet<ProjectId> = HashSet::new();
    let mut emitted_sessions: HashSet<SessionId> = HashSet::new();
    let mut pack_hashes: BTreeSet<ContentHash> = BTreeSet::new();
    let mut extra_pack_hashes: BTreeSet<ContentHash> = BTreeSet::new();
    let mut eager_chunks: BTreeSet<ContentHash> = BTreeSet::new();
    let mut mirror_chunks: BTreeSet<ContentHash> = BTreeSet::new();
    let mut touched_sessions: HashSet<SessionId> = HashSet::new();
    let mut max_hlc: Option<Hlc> = after_hlc;

    let bump_hlc = |cur: &mut Option<Hlc>, candidate: Hlc| {
        *cur = Some(match *cur {
            Some(prev) => prev.max(candidate),
            None => candidate,
        });
    };

    let is_newer = |hlc: Hlc| -> bool {
        match after_hlc {
            Some(bound) => hlc > bound,
            None => true,
        }
    };

    // Helper closure to ensure parent ProjectUpsert is emitted before any child SessionUpsert.
    let mut ensure_project_emitted =
        |project_id: &ProjectId, events: &mut Vec<HwalEvent>, max_hlc: &mut Option<Hlc>| {
            if !emitted_projects.insert(project_id.clone()) {
                return;
            }
            if let Some(proj) = projects_by_id.get(project_id) {
                let hlc = proj.updated_hlc.max(proj.name_hlc);
                bump_hlc(max_hlc, hlc);
                events.push(HwalEvent {
                    event_id: deterministic_event_id(&format!(
                        "ts-proj:{}:{}",
                        proj.project_id, hlc
                    )),
                    hlc,
                    payload: HwalEventPayload::ProjectUpsert {
                        project_id: proj.project_id.clone(),
                        org_id: proj.org_id.clone(),
                        name: proj.name.clone(),
                        project_kind: proj.kind,
                        git_root_commit: proj.git_root_commit.clone(),
                        git_remote_url: proj.git_remote_url.clone(),
                        harnesses: proj.harnesses.clone(),
                        created_at: proj.created_at.clone(),
                    },
                });
            }
        };

    // 1. Emit projects updated after cursor.
    for proj in &all_projects {
        let hlc = proj.updated_hlc.max(proj.name_hlc);
        if is_newer(hlc) {
            ensure_project_emitted(&proj.project_id, &mut events, &mut max_hlc);
        }
    }

    // 2. Collect sessions & snapshots/heads updated after cursor.
    let mut head_events: Vec<HwalEvent> = Vec::new();
    for session in &all_sessions {
        let mut session_needs_emit = is_newer(session.updated_hlc);

        if let Some(heads) = all_heads_grouped.get(&session.session_id) {
            for head in heads {
                let snapshots =
                    db.list_snapshots_for_head(session.session_id, &head.head_id, usize::MAX)?;
                // `list_snapshots_for_head` returns DESC; replay chronologically ASC.
                for snap in snapshots.into_iter().rev() {
                    if !is_newer(snap.hlc) && !is_newer(head.updated_hlc) {
                        continue;
                    }
                    let Some(ref pack_hash) = snap.pack_hash else {
                        continue;
                    };
                    if !cas.has_pack(pack_hash.as_str()) {
                        continue;
                    }
                    session_needs_emit = true;
                    touched_sessions.insert(session.session_id);
                    pack_hashes.insert(pack_hash.clone());
                    bump_hlc(&mut max_hlc, snap.hlc);

                    let mut required_chunks: Vec<ContentHash> = Vec::new();
                    let mut snap_turn_blobs: Vec<ContentHash> = Vec::new();
                    for art in &snap.artifacts {
                        for ch in &art.chunk_hashes {
                            required_chunks.push(ch.clone());
                            match art.artifact_kind {
                                ArtifactKind::NativeMirror => {
                                    if cas.has_chunk(ch.as_str()) {
                                        mirror_chunks.insert(ch.clone());
                                    }
                                }
                                ArtifactKind::User | ArtifactKind::Context => {
                                    if cas.has_chunk(ch.as_str()) {
                                        eager_chunks.insert(ch.clone());
                                        snap_turn_blobs.push(ch.clone());
                                    }
                                }
                            }
                        }
                    }

                    head_events.push(HwalEvent {
                        event_id: deterministic_event_id(&format!(
                            "ts-head:{}:{}:{}:{}",
                            session.session_id, head.head_id, snap.snapshot_hash, snap.hlc
                        )),
                        hlc: snap.hlc,
                        payload: HwalEventPayload::HeadAdvance {
                            project_id: session.project_id.clone(),
                            session_id: session.session_id,
                            head_id: head.head_id.clone(),
                            harness: head.harness,
                            source_conversation_id: head.source_conversation_id.clone(),
                            snapshot_hash: snap.snapshot_hash.clone(),
                            tip_turn_hash: snap.tip_turn_hash.clone(),
                            pack_hash: pack_hash.clone(),
                            required_chunks,
                            turn_blob_chunks: snap_turn_blobs,
                            forked_from: head.forked_from.clone(),
                        },
                    });
                }
            }
        }

        if session_needs_emit {
            touched_sessions.insert(session.session_id);
        }
    }

    // Check tag deltas to see if any untouched session had tag updates after cursor.
    let mut tag_events: Vec<HwalEvent> = Vec::new();
    for rec in &all_tag_records {
        if is_newer(rec.added_hlc) {
            touched_sessions.insert(rec.session_id);
            bump_hlc(&mut max_hlc, rec.added_hlc);
            tag_events.push(HwalEvent {
                event_id: deterministic_event_id(&format!(
                    "ts-tag-add:{}:{}:{}",
                    rec.session_id, rec.tag, rec.added_hlc
                )),
                hlc: rec.added_hlc,
                payload: HwalEventPayload::TagDelta {
                    session_id: rec.session_id,
                    tag: rec.tag.clone(),
                    op: TagOp::Add,
                },
            });
        }
        if let Some(del_hlc) = rec.deleted_hlc {
            if is_newer(del_hlc) {
                touched_sessions.insert(rec.session_id);
                bump_hlc(&mut max_hlc, del_hlc);
                tag_events.push(HwalEvent {
                    event_id: deterministic_event_id(&format!(
                        "ts-tag-del:{}:{}:{}",
                        rec.session_id, rec.tag, del_hlc
                    )),
                    hlc: del_hlc,
                    payload: HwalEventPayload::TagDelta {
                        session_id: rec.session_id,
                        tag: rec.tag.clone(),
                        op: TagOp::Remove,
                    },
                });
            }
        }
    }

    // Emit parent ProjectUpsert + SessionUpsert for every touched session in deterministic order.
    let mut ordered_touched: Vec<SessionId> = touched_sessions.into_iter().collect();
    ordered_touched.sort();
    for sid in &ordered_touched {
        if let Some(sess) = sessions_by_id.get(sid) {
            ensure_project_emitted(&sess.project_id, &mut events, &mut max_hlc);
            if emitted_sessions.insert(sess.session_id) {
                bump_hlc(&mut max_hlc, sess.updated_hlc);
                events.push(HwalEvent {
                    event_id: deterministic_event_id(&format!(
                        "ts-sess:{}:{}",
                        sess.session_id, sess.updated_hlc
                    )),
                    hlc: sess.updated_hlc,
                    payload: HwalEventPayload::SessionUpsert {
                        project_id: sess.project_id.clone(),
                        session_id: sess.session_id,
                        display_slug: sess.display_slug.clone(),
                        title: sess.title.clone(),
                        origin_harness: sess.origin_harness,
                        origin_conversation_id: sess.origin_conversation_id.clone(),
                        origin_device_id: sess.origin_device_id.clone(),
                        visibility: sess.visibility,
                        archived: sess.archived,
                        created_at: sess.created_at.clone(),
                    },
                });
            }

            // Collect any historical turn packs (e.g. preserved after local snapshot coalescing)
            // and disaggregated text blob chunks for touched sessions so zero turns are lost.
            let turns = db.list_turns_for_session(*sid)?;
            for turn in turns {
                if let Some(ref ph) = turn.pack_hash {
                    if !pack_hashes.contains(ph) && cas.has_pack(ph.as_str()) {
                        extra_pack_hashes.insert(ph.clone());
                    }
                }
                for blob_hash in extract_turn_blob_hashes(&turn.content) {
                    if cas.has_chunk(blob_hash.as_str()) {
                        eager_chunks.insert(blob_hash);
                    }
                }
                if let Some(ref thinking) = turn.thinking {
                    for blob_hash in extract_turn_blob_hashes(thinking) {
                        if cas.has_chunk(blob_hash.as_str()) {
                            eager_chunks.insert(blob_hash);
                        }
                    }
                }
            }
        }
    }

    // Keep FK-safe ordering: ProjectUpsert -> SessionUpsert -> HeadAdvance -> TagDelta.
    head_events.sort_by(|a, b| a.hlc.cmp(&b.hlc).then_with(|| a.event_id.cmp(&b.event_id)));
    tag_events.sort_by(|a, b| a.hlc.cmp(&b.hlc).then_with(|| a.event_id.cmp(&b.event_id)));
    events.extend(head_events);
    events.extend(tag_events);

    if max_hlc.is_none() {
        max_hlc = db.max_vault_hlc()?;
    }

    Ok(PeerDeltaResponse {
        protocol_version: PEER_PROTOCOL_VERSION,
        writer_device_id: local_device_id.to_string(),
        server_latest_hlc: max_hlc.map(|h| h.encode()),
        events,
        pack_hashes: pack_hashes.into_iter().collect(),
        extra_pack_hashes: extra_pack_hashes.into_iter().collect(),
        eager_chunks: eager_chunks.into_iter().collect(),
        mirror_chunks: mirror_chunks.into_iter().collect(),
    })
}
