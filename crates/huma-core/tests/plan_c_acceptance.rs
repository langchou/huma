//! Huma v2.1.0 Plan C Core Engine Acceptance Tests:
//! 1. Zero-Noop Ingest Snapshot Amplification Fix
//! 2. Semantic Turn Content Disaggregation & Lossless HWAL1 Replay
//! 3. `HPAK1` Append-Only Packfiles, `HWAL1.objectLocations`, & Idempotent DB Migration 0002
//! 4. Lossless Local Snapshot Coalescing, Pending Outbox Pruning, & Orphan CAS Cleanup

use chrono::{DateTime, Utc};
use huma_core::cas::{encode_hpack1, pack_entry_for_snapshot, pack_entry_for_turn, LocalCasStore};
use huma_core::compact_local::{
    coalesce_local_storage_at, LocalCoalesceOptions,
};
use huma_core::db::{
    RemoteObjectRecord, V2Database, CURRENT_SCHEMA_VERSION, INITIAL_SCHEMA_VERSION,
    MIGRATION_0001_INITIAL_V2,
};
use huma_core::disagg::{rehydrate_turn_content, TURN_BLOB_TOKEN_PREFIX};
use huma_core::dlp::DefaultDlpScanner;
use huma_core::fingerprint::ProjectIdentity;
use huma_core::hash::{hash_snapshot, SnapshotHashInput};
use huma_core::hlc::HlcClock;
use huma_core::ids::{HarnessId, ProjectId};
use huma_core::ingest::{
    create_explicit_fork, hydrate_head_snapshot, ingest_exported_session, synthesize_heads,
    ExplicitForkRequest, IngestArtifact, IngestRequest, IngestTurn, SynthesizeRequest,
};
use huma_core::model::{
    ArtifactKind, ForkReason, HwalEvent, HwalEventPayload, ProjectKind, SnapshotKind,
    SnapshotObject, TurnObject, TurnRole, TurnStatus, TurnType,
};
use huma_core::packfile::{
    decode_packfile_index, decode_text_packfile, encode_mirror_packfile, encode_text_packfile,
    extract_mirror_entry_slice, read_packfile_trailer, PackClass, PackObjectKind, PackObjectLoc,
    PackfileEntryInput, HPAK1_DEFAULT_ZSTD_LEVEL,
};
use huma_core::traits::{CasStore, DlpPolicy, HPACK_CODEC_ZSTD};
use huma_core::wal::{
    apply_hwal_segment_with_cas, deserialize_hwal_segment, drain_and_mark_outbox_to_hwal,
    hwal_event_to_outbox_record, serialize_hwal_segment, HwalSegment,
};
use rusqlite::{params, Connection};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use uuid::Uuid;

fn demo_project() -> ProjectIdentity {
    ProjectIdentity {
        project_id: ProjectId::new("git-abcdef0123456789").unwrap(),
        name: "huma-v210".to_string(),
        kind: ProjectKind::Git,
        root_path: None,
        git_root_commit: Some("2222222222222222222222222222222222222222".to_string()),
        git_remote_url: Some("github.com/langchou/huma".to_string()),
        raw_git_remote_url: None,
        code_commit_sha: None,
        code_branch: None,
    }
}

fn make_turn(step: u64, role: TurnRole, content: impl Into<String>, created_at: &str) -> IngestTurn {
    IngestTurn {
        step_index: Some(step),
        role,
        turn_type: TurnType::Message,
        content: content.into(),
        thinking: None,
        tool_calls: Vec::new(),
        model: Some("claude-sonnet-4".to_string()),
        status: TurnStatus::Completed,
        usage: None,
        code_provenance: None,
        created_at: created_at.to_string(),
        metadata: None,
    }
}

fn count_cas_files(root: &Path, subdir: &str, ext: &str) -> usize {
    let base = root.join("objects").join(subdir);
    let Ok(buckets) = fs::read_dir(base) else {
        return 0;
    };
    let mut count = 0usize;
    for bucket in buckets.flatten() {
        let Ok(entries) = fs::read_dir(bucket.path()) else {
            continue;
        };
        for entry in entries.flatten() {
            if entry.path().extension().and_then(|e| e.to_str()) == Some(ext) {
                count += 1;
            }
        }
    }
    count
}

// ---------------------------------------------------------------------------
// 1. Zero-Noop Ingest Snapshot Amplification Regression Test
// ---------------------------------------------------------------------------

#[test]
fn regression_zero_noop_ingest_10x_produces_single_snapshot_pack_and_head_outbox() {
    let tmp = tempfile::tempdir().unwrap();
    let db = V2Database::open(tmp.path().join("index.db")).unwrap();
    let cas = LocalCasStore::open(tmp.path().join("cas")).unwrap();
    let clock = HlcClock::for_device("mac-noop-test");
    let dlp = DefaultDlpScanner::new();
    let policy = DlpPolicy::enterprise_default();
    let proj = demo_project();

    let base_req = |cycle: usize, kind: SnapshotKind| IngestRequest {
        device_id: "mac-noop-test".to_string(),
        harness: HarnessId::ClaudeCode,
        conversation_id: Some("conv-unchanged-10x".to_string()),
        title: "Plan C Zero-Noop Regression".to_string(),
        project_identity_override: Some(proj.clone()),
        tags: vec!["plan-c".to_string(), "sync".to_string()],
        created_at: "2026-12-04T01:00:00Z".to_string(),
        updated_at: format!("2026-12-04T01:{cycle:02}:00Z"),
        source_mtime_ms: Some(1_733_300_000_000 + (cycle as i64) * 1_000),
        turns: vec![
            make_turn(0, TurnRole::User, "Explain HPAK1 packfiles", "2026-12-04T01:00:00Z"),
            make_turn(
                1,
                TurnRole::Assistant,
                "HPAK1 bundles small packs into solid Zstd containers.",
                "2026-12-04T01:00:05Z",
            ),
        ],
        artifacts: vec![
            IngestArtifact {
                relative_path: "plan.md".to_string(),
                artifact_kind: ArtifactKind::User,
                bytes: b"# Architecture Plan\nZero-noop ingest.\n".to_vec(),
                mime_type: Some("text/markdown".to_string()),
            },
            IngestArtifact {
                relative_path: ".huma-native/claude_code/session.jsonl".to_string(),
                artifact_kind: ArtifactKind::NativeMirror,
                bytes: b"{\"step\":0}\n{\"step\":1}\n".to_vec(),
                mime_type: Some("application/x-ndjson".to_string()),
            },
        ],
        context_markdown: Some("# Context\nStable context summary.\n".to_string()),
        snapshot_kind: kind,
        checkpoint_name: None,
        ..Default::default()
    };

    // Initial ingest (#1)
    let first = ingest_exported_session(
        &base_req(0, SnapshotKind::HeadLatest),
        &db,
        &cas,
        &clock,
        &dlp,
        &policy,
    )
    .unwrap();
    assert!(first.created_new_session);
    assert!(first.created_new_head);
    assert_eq!(first.turns_added, 2);
    assert!(first.outbox_events_added >= 1);

    let initial_outbox_total = db.list_all_outbox_events(1000).unwrap().len();
    let initial_head_advances = db
        .list_all_outbox_events(1000)
        .unwrap()
        .iter()
        .filter(|e| e.event_type == "head_advance")
        .count();
    assert_eq!(initial_head_advances, 1);

    // Re-ingest the exact same unchanged session 10 more times (mixing Auto & HeadLatest)!
    for cycle in 1..=10 {
        let kind = if cycle % 2 == 0 {
            SnapshotKind::HeadLatest
        } else {
            SnapshotKind::Auto
        };
        let out = ingest_exported_session(
            &base_req(cycle, kind),
            &db,
            &cas,
            &clock,
            &dlp,
            &policy,
        )
        .unwrap();

        assert!(!out.created_new_session);
        assert!(!out.created_new_head);
        assert_eq!(out.turns_added, 0);
        assert_eq!(out.artifacts_stored, 0);
        assert_eq!(out.outbox_events_added, 0);
        assert_eq!(out.snapshot_hash, first.snapshot_hash);
        assert_eq!(out.pack_hash, first.pack_hash);
        assert!(out.events.is_empty());
    }

    // Proof: 1 snapshot, 1 .hpack, 1 head_advance outbox event (0 total growth across 10 cycles)!
    let snapshots = db
        .list_snapshots_for_head(first.session_id, &first.head_id, 100)
        .unwrap();
    assert_eq!(snapshots.len(), 1);
    assert_eq!(count_cas_files(cas.root_dir(), "packs", "hpack"), 1);

    let outbox_after = db.list_all_outbox_events(1000).unwrap();
    assert_eq!(outbox_after.len(), initial_outbox_total);
    assert_eq!(
        outbox_after
            .iter()
            .filter(|e| e.event_type == "head_advance")
            .count(),
        1
    );

    // Verify real changes DO bypass short-circuit cleanly:
    // (a) explicit checkpoint with 0 new turns
    let mut cp_req = base_req(11, SnapshotKind::Checkpoint);
    cp_req.checkpoint_name = Some("release-2.1.0".to_string());
    let cp_out = ingest_exported_session(&cp_req, &db, &cas, &clock, &dlp, &policy).unwrap();
    assert_ne!(cp_out.snapshot_hash, first.snapshot_hash);
    assert_eq!(cp_out.outbox_events_added, 1);

    // (b) modified artifact bytes
    let mut art_req = base_req(12, SnapshotKind::HeadLatest);
    art_req.artifacts[0].bytes = b"# Architecture Plan v2\nUpdated!\n".to_vec();
    let art_out = ingest_exported_session(&art_req, &db, &cas, &clock, &dlp, &policy).unwrap();
    assert_ne!(art_out.snapshot_hash, cp_out.snapshot_hash);
    assert_eq!(art_out.outbox_events_added, 1);

    // (c) changed title
    let mut title_req = art_req.clone();
    title_req.title = "Renamed Session Title".to_string();
    let title_out = ingest_exported_session(&title_req, &db, &cas, &clock, &dlp, &policy).unwrap();
    assert_ne!(title_out.snapshot_hash, art_out.snapshot_hash);
    assert_eq!(title_out.outbox_events_added, 2); // SessionUpsert + HeadAdvance

    // (d) newly added tag
    let mut tag_req = title_req;
    tag_req.tags.push("new-tag".to_string());
    let tag_out = ingest_exported_session(&tag_req, &db, &cas, &clock, &dlp, &policy).unwrap();
    assert_ne!(tag_out.snapshot_hash, title_out.snapshot_hash);
    assert_eq!(tag_out.outbox_events_added, 2); // HeadAdvance + TagDelta
}

// ---------------------------------------------------------------------------
// 2. Semantic Turn Content Disaggregation (>85% Savings + Exact Replay)
// ---------------------------------------------------------------------------

#[test]
fn acceptance_disaggregation_30_sessions_achieves_85pct_wire_reduction_and_exact_replay() {
    let tmp = tempfile::tempdir().unwrap();
    let db_pc1 = V2Database::open(tmp.path().join("pc1.db")).unwrap();
    let db_pc2 = V2Database::open(tmp.path().join("pc2.db")).unwrap();
    let cas_pc1 = LocalCasStore::open(tmp.path().join("cas1")).unwrap();
    let cas_pc2 = LocalCasStore::open(tmp.path().join("cas2")).unwrap();
    let clock1 = HlcClock::for_device("pc-1-disagg");
    let clock2 = HlcClock::for_device("pc-2-disagg");
    let dlp = DefaultDlpScanner::new();
    let policy = DlpPolicy::enterprise_default();
    let proj = demo_project();

    // Use a real 32+ KiB Rust source file from this crate (`src/cas.rs`) for authentic entropy.
    let shared_source_file = include_str!("../src/cas.rs");
    assert!(shared_source_file.len() > 32 * 1024 && shared_source_file.len() <= 64 * 1024);
    let search_anchor = "atomic_write_immutable";

    let mirror_bytes: Vec<u8> = (0..12_000).map(|i| ((i * 31 + 17) % 251) as u8).collect();
    let mut session_originals = Vec::new();
    let mut total_uncompressed_turns = 0usize;
    let mut total_hpack_wire_bytes = 0usize;
    let mut total_baseline_hpack_wire_bytes = 0usize;

    for idx in 0..30 {
        let turn_text = format!(
            "Session #{idx:02}: please audit `{search_anchor}` in this file:\n```rust\n{shared_source_file}```\nFocus on overflow check #{idx}."
        );
        total_uncompressed_turns += turn_text.len();

        let out = ingest_exported_session(
            &IngestRequest {
                device_id: "pc-1-disagg".to_string(),
                harness: HarnessId::Cursor,
                conversation_id: Some(format!("conv-disagg-{idx:02}")),
                title: format!("Audit session {idx:02}"),
                project_identity_override: Some(proj.clone()),
                turns: vec![make_turn(
                    0,
                    TurnRole::User,
                    turn_text.clone(),
                    &format!("2026-12-04T02:{idx:02}:00Z"),
                )],
                artifacts: vec![IngestArtifact {
                    relative_path: ".huma-native/cursor/state.vscdb".to_string(),
                    artifact_kind: ArtifactKind::NativeMirror,
                    bytes: mirror_bytes.clone(),
                    mime_type: Some("application/x-sqlite3".to_string()),
                }],
                snapshot_kind: SnapshotKind::HeadLatest,
                ..Default::default()
            },
            &db_pc1,
            &cas_pc1,
            &clock1,
            &dlp,
            &policy,
        )
        .unwrap();

        // Local SQLite & FTS5 on PC1 immediately hold the FULL original sanitized text!
        let local_turns = db_pc1.list_turns_for_session(out.session_id).unwrap();
        assert_eq!(local_turns[0].content, turn_text);

        // Compute apples-to-apples baseline HPACK1 wire size WITHOUT disaggregation
        let full_snap = db_pc1.get_snapshot(&out.snapshot_hash).unwrap().unwrap();
        let (_, baseline_wire, _) = encode_hpack1(
            &[
                pack_entry_for_turn(&local_turns[0]).unwrap(),
                pack_entry_for_snapshot(&full_snap).unwrap(),
            ],
            HPACK_CODEC_ZSTD,
        )
        .unwrap();
        total_baseline_hpack_wire_bytes += baseline_wire.len();

        // Wire .hpack stores ONLY the compact placeholder token, NOT the 33 KiB source file!
        let pack_wire = cas_pc1.read_pack_wire(out.pack_hash.as_str()).unwrap().unwrap();
        total_hpack_wire_bytes += pack_wire.len();
        let pack_entries = cas_pc1.read_pack(out.pack_hash.as_str()).unwrap().unwrap();
        let wire_turn: TurnObject = serde_json::from_slice(&pack_entries[0].payload).unwrap();
        assert!(wire_turn.content.contains(TURN_BLOB_TOKEN_PREFIX));
        assert!(wire_turn.content.len() < 300);

        session_originals.push((out.session_id, out.head_id, turn_text));
    }

    // Local FTS5 search finds a deep symbol from the 33 KiB block across all 30 sessions!
    let fts_pc1 = db_pc1
        .search_sessions_and_turns(search_anchor, 50)
        .unwrap();
    assert!(fts_pc1.used_fts5);
    assert_eq!(fts_pc1.turns.len(), 30);

    // Drain HWAL1 and verify turn_blob_chunks are separated cleanly from heavy native_mirror chunks!
    let batch = drain_and_mark_outbox_to_hwal(&db_pc1, "pc-1-disagg", "r2", 1000)
        .unwrap()
        .expect("expected drained HWAL1");

    let mut all_turn_blob_chunks = BTreeSet::new();
    let mut all_required_chunks = BTreeSet::new();
    for ev in &batch.segment.events {
        if let HwalEventPayload::HeadAdvance {
            pack_hash,
            required_chunks,
            turn_blob_chunks,
            ..
        } = &ev.payload
        {
            assert_eq!(turn_blob_chunks.len(), 1);
            // required_chunks includes both the turn_blob_chunk and the native_mirror chunk (2 total)
            assert_eq!(required_chunks.len(), 2);
            assert!(required_chunks.contains(&turn_blob_chunks[0]));
            all_turn_blob_chunks.extend(turn_blob_chunks.iter().cloned());
            all_required_chunks.extend(required_chunks.iter().cloned());

            // Copy ONLY .hpack first (neither turn_blob nor native_mirror chunks yet!)
            let pw = cas_pc1.read_pack_wire(pack_hash.as_str()).unwrap().unwrap();
            cas_pc2.put_pack_wire(pack_hash.as_str(), &pw).unwrap();
        }
    }

    // All 30 sessions share ONE single deduplicated TurnBlob chunk!
    assert_eq!(all_turn_blob_chunks.len(), 1);
    assert_eq!(all_required_chunks.len(), 2); // 1 shared TurnBlob + 1 shared NativeMirror

    let single_blob_wire_bytes = cas_pc1
        .read_chunk_wire(all_turn_blob_chunks.iter().next().unwrap().as_str())
        .unwrap()
        .unwrap()
        .len();
    let total_disagg_wire_bytes = total_hpack_wire_bytes + single_blob_wire_bytes;
    let savings_ratio = 1.0 - (total_disagg_wire_bytes as f64 / total_uncompressed_turns as f64);
    assert!(
        savings_ratio > 0.85,
        "expected >85% wire payload reduction across 30 sessions, got {:.2}% (raw={}, wire={})",
        savings_ratio * 100.0,
        total_uncompressed_turns,
        total_disagg_wire_bytes
    );

    // Also verify >85% wire savings apples-to-apples against 30 Zstd-compressed HPACK1 packs
    // WITHOUT disaggregation!
    let savings_vs_zstd =
        1.0 - (total_disagg_wire_bytes as f64 / total_baseline_hpack_wire_bytes as f64);
    assert!(
        savings_vs_zstd > 0.85,
        "expected >85% wire savings vs 30x Zstd HPACK1 baseline, got {:.2}% (baseline={}, disagg={})",
        savings_vs_zstd * 100.0,
        total_baseline_hpack_wire_bytes,
        total_disagg_wire_bytes
    );

    let wal_wire = serialize_hwal_segment(&batch.segment).unwrap();
    let decoded_wal = deserialize_hwal_segment(&wal_wire).unwrap();

    // Replay Stage A on PC2 (before downloading TurnBlob chunks): succeeds cleanly with readable placeholder!
    let r_lazy = apply_hwal_segment_with_cas(&db_pc2, &decoded_wal, &clock2, Some(&cas_pc2)).unwrap();
    assert_eq!(r_lazy.turns_indexed_from_packs, 30);
    let lazy_turn = db_pc2.list_turns_for_session(session_originals[0].0).unwrap();
    assert!(lazy_turn[0].content.contains(TURN_BLOB_TOKEN_PREFIX));

    // Replay Stage B on PC2: fetch ONLY `turn_blob_chunks` (skip heavy `native_mirror` chunks!)
    for ch in &all_turn_blob_chunks {
        let cw = cas_pc1.read_chunk_wire(ch.as_str()).unwrap().unwrap();
        cas_pc2.put_chunk_wire(ch.as_str(), &cw).unwrap();
    }
    apply_hwal_segment_with_cas(&db_pc2, &decoded_wal, &clock2, Some(&cas_pc2)).unwrap();

    // Every single one of the 30 sessions is now restored BYTE-FOR-BYTE IDENTICAL in PC2 SQLite + FTS5,
    // while heavy native_mirror remains lazily unhydrated!
    for (sid, hid, orig_text) in &session_originals {
        let pc2_turns = db_pc2.list_turns_for_session(*sid).unwrap();
        assert_eq!(pc2_turns.len(), 1);
        assert_eq!(&pc2_turns[0].content, orig_text);

        let pc2_head = db_pc2.get_head(*sid, hid).unwrap().unwrap();
        assert!(pc2_head.has_native_mirror);
        assert!(!pc2_head.native_mirror_hydrated);
    }

    let fts_pc2 = db_pc2
        .search_sessions_and_turns(search_anchor, 50)
        .unwrap();
    assert!(fts_pc2.used_fts5);
    assert_eq!(fts_pc2.turns.len(), 30);

    // Direct rehydrate helper also returns (exact_text, true)
    let (rehydrated, all_present) = rehydrate_turn_content(&lazy_turn[0].content, &cas_pc2).unwrap();
    assert!(all_present);
    assert_eq!(rehydrated, session_originals[0].2);
}

// ---------------------------------------------------------------------------
// 3. HPAK1 Packfiles, HWAL1.objectLocations & Idempotent DB Migration 0002
// ---------------------------------------------------------------------------

#[test]
fn acceptance_hpak1_containers_hwal_backward_compat_and_idempotent_db_migration_0002() {
    let tmp = tempfile::tempdir().unwrap();
    let cas = LocalCasStore::open(tmp.path().join("cas")).unwrap();

    // Encode Text packfile containing real HPACK1 + TurnBlob payloads
    let blob_rec = cas.store_blob(b"fn shared() { println!(\"hello HPAK1\"); }").unwrap();
    let blob_hash = blob_rec.chunk_hashes[0].as_str().to_string();
    let blob_wire = cas.read_chunk_wire(&blob_hash).unwrap().unwrap();

    let text_entries = vec![
        PackfileEntryInput {
            kind: PackObjectKind::Pack,
            hash: format!("{:064x}", 0x101),
            bytes: b"HPACK1-simulated-pack-payload-A".to_vec(),
            raw_bytes: 31,
        },
        PackfileEntryInput {
            kind: PackObjectKind::TurnBlob,
            hash: blob_hash.clone(),
            bytes: blob_wire.clone(),
            raw_bytes: blob_rec.total_raw_bytes,
        },
    ];
    let text_pack = encode_text_packfile(&text_entries, HPAK1_DEFAULT_ZSTD_LEVEL).unwrap();
    let decoded_text = decode_text_packfile(&text_pack.bytes).unwrap();
    assert_eq!(decoded_text.len(), 2);
    assert_eq!(decoded_text[1].kind, PackObjectKind::TurnBlob);
    assert_eq!(decoded_text[1].bytes, blob_wire);

    // Encode Mirror packfile containing FastCDC chunks & verify exact Range slicing
    let c1 = cas.put_chunk_raw(&vec![0x11u8; 4096]).unwrap();
    let c2 = cas.put_chunk_raw(&vec![0x22u8; 8192]).unwrap();
    let c1_wire = cas.read_chunk_wire(c1.chunk_hash.as_str()).unwrap().unwrap();
    let c2_wire = cas.read_chunk_wire(c2.chunk_hash.as_str()).unwrap().unwrap();

    let mirror_pack = encode_mirror_packfile(&[
        PackfileEntryInput {
            kind: PackObjectKind::Chunk,
            hash: c1.chunk_hash.as_str().to_string(),
            bytes: c1_wire.clone(),
            raw_bytes: c1.raw_bytes,
        },
        PackfileEntryInput {
            kind: PackObjectKind::Chunk,
            hash: c2.chunk_hash.as_str().to_string(),
            bytes: c2_wire.clone(),
            raw_bytes: c2.raw_bytes,
        },
    ])
    .unwrap();

    let (idx_off, idx_len) =
        read_packfile_trailer(&mirror_pack.bytes[mirror_pack.bytes.len() - 16..]).unwrap();
    let idx = decode_packfile_index(
        &mirror_pack.bytes[idx_off as usize..(idx_off as usize + idx_len as usize)],
    )
    .unwrap();
    assert_eq!(idx.pack_class, PackClass::Mirror);
    assert_eq!(idx.entries.len(), 2);

    let sliced_c2 = extract_mirror_entry_slice(
        &mirror_pack.bytes,
        idx.entries[1].offset,
        idx.entries[1].length,
    )
    .unwrap();
    assert_eq!(sliced_c2, c2_wire);

    // HWAL1 backward compatibility: legacy v2.0.0 JSON without `objectLocations` / `turnBlobChunks`
    let clock = HlcClock::for_device("pc-legacy");
    let hlc = clock.tick();
    let sid = huma_core::ids::SessionId::new_random_v7();
    let legacy_json = serde_json::json!({
        "format": "HWAL1",
        "writerDeviceId": "pc-legacy",
        "hlcMin": hlc.encode(),
        "hlcMax": hlc.encode(),
        "events": [{
            "eventId": Uuid::now_v7(),
            "hlc": hlc.encode(),
            "kind": "head_advance",
            "projectId": "git-abcdef0123456789",
            "sessionId": sid,
            "headId": "pc-legacy:claude-code:main",
            "harness": "claude-code",
            "sourceConversationId": "conv-v200",
            "snapshotHash": format!("{:064x}", 1),
            "tipTurnHash": null,
            "packHash": format!("{:064x}", 2),
            "requiredChunks": [],
            "forkedFrom": null
        }]
    });
    let legacy_bytes = serde_json::to_vec(&legacy_json).unwrap();
    let parsed_legacy = deserialize_hwal_segment(&legacy_bytes).unwrap();
    assert!(parsed_legacy.object_locations.is_empty());

    // HWAL1 v2.1.0 with `objectLocations` round-trips cleanly
    let loc = PackObjectLoc {
        object_kind: "chunk".to_string(),
        object_hash: c2.chunk_hash.as_str().to_string(),
        packfile_key: "v2/packfiles/mirror/m-0001.hpak".to_string(),
        offset: idx.entries[1].offset,
        length: idx.entries[1].length,
        pack_class: PackClass::Mirror,
        wire_bytes: c2_wire.len() as u64,
    };
    let v210_seg = HwalSegment::new("pc-v210", parsed_legacy.events.clone())
        .unwrap()
        .with_object_locations(vec![loc.clone()]);
    let v210_wire = serialize_hwal_segment(&v210_seg).unwrap();
    let v210_parsed = deserialize_hwal_segment(&v210_wire).unwrap();
    assert_eq!(v210_parsed.object_locations, vec![loc.clone()]);

    // Migration 0002: simulate an existing v2.0.1 DB (version = 1, 5-column remote_objects)
    let legacy_db_path = tmp.path().join("legacy_v201.db");
    {
        let raw_conn = Connection::open(&legacy_db_path).unwrap();
        raw_conn.execute_batch(MIGRATION_0001_INITIAL_V2).unwrap();
        raw_conn
            .execute(
                "INSERT INTO schema_migrations(version, applied_at) VALUES (?1, '2026-12-01T00:00:00Z')",
                params![INITIAL_SCHEMA_VERSION],
            )
            .unwrap();
        raw_conn
            .execute(
                "INSERT INTO remote_objects(remote_name, object_kind, object_hash, wire_bytes, synced_at)
                 VALUES ('r2', 'pack', ?1, 2048, '2026-12-01T01:00:00Z')",
                params![format!("{:064x}", 0xAA)],
            )
            .unwrap();
    }

    // Opening with V2Database migrates smoothly to v2 and preserves legacy rows!
    let db = V2Database::open(&legacy_db_path).unwrap();
    assert_eq!(db.schema_version().unwrap(), CURRENT_SCHEMA_VERSION);
    let legacy_row = db
        .get_remote_object("r2", "pack", &format!("{:064x}", 0xAA))
        .unwrap()
        .expect("legacy remote_object preserved");
    assert_eq!(legacy_row.wire_bytes, 2048);
    assert_eq!(legacy_row.packfile_key, None);

    // Upsert packfile-backed entries and query via get_remote_object + list_remote_packfiles
    let rec_c1 = RemoteObjectRecord::from_pack_loc(
        "r2",
        &PackObjectLoc {
            object_kind: "chunk".to_string(),
            object_hash: c1.chunk_hash.as_str().to_string(),
            packfile_key: "v2/packfiles/mirror/m-0001.hpak".to_string(),
            offset: idx.entries[0].offset,
            length: idx.entries[0].length,
            pack_class: PackClass::Mirror,
            wire_bytes: c1_wire.len() as u64,
        },
        "2026-12-04T05:00:00Z",
    );
    let rec_c2 = RemoteObjectRecord::from_pack_loc("r2", &loc, "2026-12-04T05:00:01Z");
    db.upsert_remote_object(&rec_c1).unwrap();
    db.upsert_remote_object(&rec_c2).unwrap();

    let fetched_c2 = db
        .get_remote_object("r2", "chunk", c2.chunk_hash.as_str())
        .unwrap()
        .unwrap();
    assert_eq!(fetched_c2, rec_c2);

    let packfiles = db.list_remote_packfiles("r2").unwrap();
    assert_eq!(packfiles.len(), 1);
    assert_eq!(packfiles[0].packfile_key, "v2/packfiles/mirror/m-0001.hpak");
    assert_eq!(packfiles[0].pack_class, Some(PackClass::Mirror));
    assert_eq!(packfiles[0].object_count, 2);
    assert_eq!(
        packfiles[0].total_wire_bytes,
        (c1_wire.len() + c2_wire.len()) as u64
    );

    // Partially-migrated DB (some columns already exist while schema_migrations = 1) NEVER fails!
    let partial_db_path = tmp.path().join("partial_migrated.db");
    {
        let raw_conn = Connection::open(&partial_db_path).unwrap();
        raw_conn.execute_batch(MIGRATION_0001_INITIAL_V2).unwrap();
        raw_conn
            .execute(
                "INSERT INTO schema_migrations(version, applied_at) VALUES (?1, '2026-12-01T00:00:00Z')",
                params![INITIAL_SCHEMA_VERSION],
            )
            .unwrap();
        raw_conn
            .execute("ALTER TABLE remote_objects ADD COLUMN packfile_key TEXT", [])
            .unwrap();
        raw_conn
            .execute("ALTER TABLE remote_objects ADD COLUMN pack_offset INTEGER", [])
            .unwrap();
    }
    let partial_db = V2Database::open(&partial_db_path).unwrap();
    assert_eq!(partial_db.schema_version().unwrap(), CURRENT_SCHEMA_VERSION);
    assert_eq!(partial_db.run_migrations().unwrap(), CURRENT_SCHEMA_VERSION);
}

// ---------------------------------------------------------------------------
// 4. Local Snapshot Coalescing Protects Synthesize, Fork, Checkpoint, Turns & TurnBlobs
// ---------------------------------------------------------------------------

#[test]
fn acceptance_local_coalesce_fixes_27_duplicate_spam_while_protecting_turn_blobs_and_synthesize() {
    let tmp = tempfile::tempdir().unwrap();
    let db = V2Database::open(tmp.path().join("index.db")).unwrap();
    let cas = LocalCasStore::open(tmp.path().join("cas")).unwrap();
    let clock = HlcClock::for_device("mac-prod");
    let dlp = DefaultDlpScanner::new();
    let policy = DlpPolicy::enterprise_default();
    let proj = demo_project();

    let now = DateTime::parse_from_rfc3339("2026-12-04T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc);

    // Turn 0 has a 10 KiB disaggregated code block (produces a TurnBlob .hchk chunk!)
    let big_code: String = (0..220)
        .map(|i| format!("const ITEM_{i:03}: &str = \"important_surviving_turn_blob_content\";\n"))
        .collect();
    assert!(big_code.len() > 8192);
    let turn0_text = format!("Check this module:\n```rust\n{big_code}```\n");

    let out0 = ingest_exported_session(
        &IngestRequest {
            device_id: "mac-prod".to_string(),
            harness: HarnessId::ClaudeCode,
            conversation_id: Some("conv-27-spam".to_string()),
            title: "27 Duplicate Snapshots Incident".to_string(),
            project_identity_override: Some(proj),
            created_at: "2026-12-02T00:00:00Z".to_string(),
            updated_at: "2026-12-02T00:00:00Z".to_string(),
            turns: vec![make_turn(0, TurnRole::User, turn0_text.clone(), "2026-12-02T00:00:00Z")],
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

    // Mark out0's outbox events as already uploaded (so outbox no longer pins the TurnBlob chunk —
    // compact_local MUST still protect the TurnBlob chunk via surviving turns' .hpack!).
    let _ = drain_and_mark_outbox_to_hwal(&db, "mac-prod", "gdrive", 100).unwrap();

    // Create a Fork head + a Synthesize head combining both heads
    let fork = create_explicit_fork(
        &ExplicitForkRequest {
            session_id: out0.session_id,
            source_head_id: out0.head_id.clone(),
            target_device_id: "mac-prod".to_string(),
            target_owner_actor_id: None,
            target_harness: HarnessId::Codex,
            branch_name: Some("alt".to_string()),
            fork_reason: ForkReason::ManualFork,
            target_conversation_id: None,
            bind_locally: false,
            created_at: Some("2026-12-02T01:00:00Z".to_string()),
        },
        &db,
        &cas,
        &clock,
    )
    .unwrap();
    let synth = synthesize_heads(
        &SynthesizeRequest {
            session_id: out0.session_id,
            source_head_ids: vec![out0.head_id.clone(), fork.head.head_id.clone()],
            device_id: "mac-prod".to_string(),
            owner_actor_id: None,
            harness: HarnessId::ClaudeCode,
            branch_name: Some("merged".to_string()),
            content: "Synthesized findings from both heads.".to_string(),
            note_summary: Some("Merged".to_string()),
            model: None,
            created_at: Some("2026-12-02T02:00:00Z".to_string()),
            mark_sources_synthesized: false,
        },
        &db,
        &cas,
        &clock,
        &dlp,
        &policy,
    )
    .unwrap();

    // Simulate the exact v2.0.1 production bug: 26 identical-state 0-turn Auto snapshots piled onto main head!
    let base_snap = db.get_snapshot(&out0.snapshot_hash).unwrap().unwrap();
    let mut parent_cursor = out0.snapshot_hash.clone();
    for i in 1..=26 {
        let ts = format!("2026-12-04T11:{i:02}:00Z");
        let hlc = clock.tick();
        let sh = hash_snapshot(&SnapshotHashInput {
            session_id: out0.session_id,
            head_id: out0.head_id.clone(),
            parent_snapshot_hash: Some(parent_cursor.clone()),
            tip_turn_hash: base_snap.tip_turn_hash.clone(),
            snapshot_kind: SnapshotKind::Auto,
            checkpoint_name: None,
            context_blob_sha256: base_snap.context_blob_sha256.clone(),
            artifacts: base_snap.artifacts.clone(),
            created_at: ts.clone(),
        })
        .unwrap();
        let mut snap = SnapshotObject {
            snapshot_hash: sh.clone(),
            session_id: out0.session_id,
            head_id: out0.head_id.clone(),
            parent_snapshot_hash: Some(parent_cursor.clone()),
            tip_turn_hash: base_snap.tip_turn_hash.clone(),
            snapshot_kind: SnapshotKind::Auto,
            checkpoint_name: None,
            context_blob_sha256: base_snap.context_blob_sha256.clone(),
            artifacts: base_snap.artifacts.clone(),
            pack_hash: None,
            created_at: ts.clone(),
            hlc,
        };
        let pack_rec = cas
            .write_pack(&[pack_entry_for_snapshot(&snap).unwrap()])
            .unwrap();
        snap.pack_hash = Some(pack_rec.pack_hash.clone());
        db.insert_snapshot(&snap).unwrap();
        let ev = HwalEvent {
            event_id: Uuid::now_v7(),
            hlc,
            payload: HwalEventPayload::HeadAdvance {
                project_id: out0.project_id.clone(),
                session_id: out0.session_id,
                head_id: out0.head_id.clone(),
                harness: HarnessId::ClaudeCode,
                source_conversation_id: Some("conv-27-spam".to_string()),
                snapshot_hash: sh.clone(),
                tip_turn_hash: base_snap.tip_turn_hash.clone(),
                pack_hash: pack_rec.pack_hash,
                required_chunks: Vec::new(),
                turn_blob_chunks: Vec::new(),
                forked_from: None,
            },
        };
        db.enqueue_outbox_event(&hwal_event_to_outbox_record(&ev, &ts).unwrap())
            .unwrap();
        let mut head = db.get_head(out0.session_id, &out0.head_id).unwrap().unwrap();
        head.head_snapshot_hash = Some(sh.clone());
        head.updated_hlc = hlc;
        db.upsert_head(&head).unwrap();
        parent_cursor = sh;
    }

    assert_eq!(
        db.list_snapshots_for_head(out0.session_id, &out0.head_id, 100)
            .unwrap()
            .len(),
        27
    );

    let report = coalesce_local_storage_at(
        &db,
        &cas,
        &LocalCoalesceOptions {
            dry_run: false,
            keep_recent_hours: 24,
            prune_orphan_cas: true,
            min_orphan_age_secs: 0,
        },
        now,
    )
    .unwrap();

    // out0 is protected (fork/synthesize origin!) and #26 is protected (current HEAD);
    // all 25 intermediate identical Auto duplicates (#1..#25) are folded immediately!
    assert_eq!(report.identical_snapshots_removed, 25);
    assert_eq!(report.snapshots_removed, 25);
    assert_eq!(report.outbox_events_pruned, 25);
    assert_eq!(report.orphan_packs_removed, 25);
    // CRITICAL: The disaggregated TurnBlob chunk MUST NOT be treated as an orphan!
    assert_eq!(report.orphan_chunks_removed, 0);

    // Fork & Synthesize snapshots + all turns + TurnBlob chunk remain 100% intact!
    assert!(db.get_snapshot(&fork.snapshot.snapshot_hash).unwrap().is_some());
    assert!(db.get_snapshot(&synth.snapshot.snapshot_hash).unwrap().is_some());
    let hydrated = hydrate_head_snapshot(&db, &cas, out0.session_id, &out0.head_id).unwrap();
    assert_eq!(hydrated.turns.len(), 1);
    assert_eq!(hydrated.turns[0].content, turn0_text);

    // And the TurnBlob chunk inside out0's .hpack still rehydrates byte-for-byte from CAS!
    let pack_entries = cas.read_pack(out0.pack_hash.as_str()).unwrap().unwrap();
    let wire_turn: TurnObject = serde_json::from_slice(&pack_entries[0].payload).unwrap();
    let (restored, ok) = rehydrate_turn_content(&wire_turn.content, &cas).unwrap();
    assert!(ok);
    assert_eq!(restored, turn0_text);
}
