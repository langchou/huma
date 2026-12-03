use huma_core::cas::{CasStore, LocalCasStore};
use huma_core::db::{SessionListFilter, V2Database};
use huma_core::error::CoreError;
use huma_core::fingerprint::ProjectIdentity;
use huma_core::hash::{hash_turn, sha256_hex, TurnHashInput};
use huma_core::hlc::{Hlc, HlcClock, MAX_DRIFT_MS};
use huma_core::ids::{derive_fork_conversation_uuid, HarnessId, OrgId, ProjectId, SessionId};
use huma_core::ingest::{
    create_explicit_fork, hydrate_head_snapshot, hydrate_head_snapshot_with_options,
    ingest_exported_session, resolve_restore_target_conversation_id, synthesize_heads,
    ExplicitForkRequest, HydrateOptions, IngestArtifact, IngestRequest, IngestTurn,
    SynthesizeRequest,
};
use huma_core::model::{
    ArtifactKind, DlpActionTaken, DlpStatus, ForkReason, HeadStatus, HumaEvent, Project,
    ProjectKind, SnapshotKind, ToolCall, TurnRole, TurnStatus, TurnType,
};
use huma_core::traits::{
    DlpBinaryAction, DlpBinaryVerdict, DlpFinding, DlpPolicy, DlpScanner, DlpTextResult,
};
use huma_core::wal::{
    apply_hwal_segment, apply_hwal_segment_with_cas, apply_hwal_segment_with_cas_at,
    deserialize_hwal_segment, drain_and_mark_outbox_to_hwal, serialize_hwal_segment,
};
use rusqlite::{params, Connection};
use serde_json::json;
use std::fs;
use std::time::Instant;

// ---------------------------------------------------------------------------
// Deterministic Mock DLP Scanner (isolates core_acceptance from Wave 2 dlp/)
// ---------------------------------------------------------------------------

struct MockDlpScanner;

impl MockDlpScanner {
    const SECRET_NEEDLE: &'static str = "sk-live-secret-token-999999";
}

impl DlpScanner for MockDlpScanner {
    fn sanitize_text(&self, text: &str, policy: &DlpPolicy) -> DlpTextResult {
        if !policy.enabled || !text.contains(Self::SECRET_NEEDLE) {
            return DlpTextResult {
                sanitized: text.to_string(),
                findings: Vec::new(),
                redaction_count: 0,
                blocked: false,
                status: DlpStatus::Clean,
            };
        }

        let count = text.matches(Self::SECRET_NEEDLE).count() as u32;
        let sample_hash8 = sha256_hex(Self::SECRET_NEEDLE.as_bytes())[..8].to_string();
        let placeholder = format!("[REDACTED:openai-api-key:{sample_hash8}]");
        let sanitized = text.replace(Self::SECRET_NEEDLE, &placeholder);
        let findings = vec![DlpFinding {
            rule_id: "openai-api-key".to_string(),
            match_count: count,
            sample_hash8,
            description: Some("Mock secret key".to_string()),
        }];

        DlpTextResult {
            sanitized,
            findings,
            redaction_count: count,
            blocked: policy.block_on_text_match,
            status: DlpStatus::Redacted,
        }
    }

    fn inspect_binary(&self, bytes: &[u8], policy: &DlpPolicy) -> DlpBinaryVerdict {
        if !policy.enabled {
            return DlpBinaryVerdict::Clean;
        }
        let needle = Self::SECRET_NEEDLE.as_bytes();
        let count = bytes
            .windows(needle.len())
            .filter(|w| *w == needle)
            .count() as u32;
        if count == 0 {
            return DlpBinaryVerdict::Clean;
        }
        let sample_hash8 = sha256_hex(needle)[..8].to_string();
        DlpBinaryVerdict::Matched {
            findings: vec![DlpFinding {
                rule_id: "openai-api-key".to_string(),
                match_count: count,
                sample_hash8,
                description: Some("Secret found in opaque binary mirror".to_string()),
            }],
            recommended_action: policy.binary_action,
        }
    }
}

fn demo_project_identity() -> ProjectIdentity {
    ProjectIdentity {
        project_id: ProjectId::new("git-1122334455667788").unwrap(),
        name: "huma-app".to_string(),
        kind: ProjectKind::Git,
        root_path: Some("/workspace/huma-app".to_string()),
        git_root_commit: Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string()),
        git_remote_url: Some("github.com/huma/huma-app".to_string()),
        raw_git_remote_url: Some("git@github.com:huma/huma-app.git".to_string()),
        code_commit_sha: Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_string()),
        code_branch: Some("main".to_string()),
    }
}

fn make_turn(step_index: u64, role: TurnRole, content: impl Into<String>, sec_offset: u64) -> IngestTurn {
    let mins = sec_offset / 60;
    let secs = sec_offset % 60;
    IngestTurn {
        step_index: Some(step_index),
        role,
        turn_type: TurnType::Message,
        content: content.into(),
        thinking: Some(format!("reasoning for step {step_index}")),
        tool_calls: if step_index % 5 == 0 {
            vec![ToolCall {
                id: Some(format!("call-{step_index}")),
                name: "read_file".to_string(),
                arguments: Some(json!({"path": "src/main.rs", "step": step_index})),
                output: Some(json!({"ok": true})),
                error: None,
            }]
        } else {
            Vec::new()
        },
        model: Some("claude-opus-4".to_string()),
        status: TurnStatus::Completed,
        usage: None,
        code_provenance: None,
        created_at: format!("2026-12-03T10:{mins:02}:{secs:02}Z"),
        metadata: None,
    }
}

/// Simulates syncing all pending packs, chunks, and HWAL1 events from `src` PC to `dst` PC.
fn sync_pc_to_pc(
    src_db: &V2Database,
    src_cas: &LocalCasStore,
    src_device: &str,
    dst_db: &V2Database,
    dst_cas: &LocalCasStore,
    dst_clock: &HlcClock,
    remote_name: &str,
) -> usize {
    let Some(batch) = drain_and_mark_outbox_to_hwal(src_db, src_device, remote_name, 1000).unwrap()
    else {
        return 0;
    };

    // Copy referenced packs and chunks over the wire (simulating Mode A object store sync)
    for ev in &batch.segment.events {
        if let huma_core::wal::HwalEventPayload::HeadAdvance {
            pack_hash,
            required_chunks,
            ..
        } = &ev.payload
        {
            if let Some(pack_wire) = src_cas.read_pack_wire(pack_hash.as_str()).unwrap() {
                dst_cas
                    .put_pack_wire(pack_hash.as_str(), &pack_wire)
                    .unwrap();
            }
            for chunk_hash in required_chunks {
                if let Some(chunk_wire) = src_cas.read_chunk_wire(chunk_hash.as_str()).unwrap() {
                    dst_cas
                        .put_chunk_wire(chunk_hash.as_str(), &chunk_wire)
                        .unwrap();
                }
            }
        }
    }

    let wire = serialize_hwal_segment(&batch.segment).unwrap();
    let decoded = deserialize_hwal_segment(&wire).unwrap();
    let report =
        apply_hwal_segment_with_cas(dst_db, &decoded, dst_clock, Some(dst_cas)).unwrap();
    report.events_processed
}

// ---------------------------------------------------------------------------
// §9 Scenario 1–4: Concurrency, Multi-Head Forks, Cross-Agent Handoff & Device Affinity
// ---------------------------------------------------------------------------

#[test]
fn acceptance_dual_pc_chinese_titles_zero_collision_and_search() {
    let tmp = tempfile::tempdir().unwrap();
    let db_pc1 = V2Database::open(tmp.path().join("pc1.db")).unwrap();
    let db_pc2 = V2Database::open(tmp.path().join("pc2.db")).unwrap();
    let cas_pc1 = LocalCasStore::open(tmp.path().join("cas1")).unwrap();
    let cas_pc2 = LocalCasStore::open(tmp.path().join("cas2")).unwrap();
    let clock1 = HlcClock::for_device("pc-1-mac");
    let clock2 = HlcClock::for_device("pc-2-linux");
    let dlp = MockDlpScanner;
    let policy = DlpPolicy::enterprise_default();
    let proj = demo_project_identity();

    // PC 1 creates brand-new pure-Chinese title session "帮我重构支付"
    let req1 = IngestRequest {
        device_id: "pc-1-mac".to_string(),
        harness: HarnessId::Antigravity,
        conversation_id: None,
        title: "帮我重构支付".to_string(),
        project_identity_override: Some(proj.clone()),
        turns: vec![make_turn(0, TurnRole::User, "帮我重构支付结算网关", 1)],
        ..Default::default()
    };
    let out1 = ingest_exported_session(&req1, &db_pc1, &cas_pc1, &clock1, &dlp, &policy).unwrap();

    // PC 2 concurrently creates brand-new pure-Chinese title session "排查登录超时"
    let req2 = IngestRequest {
        device_id: "pc-2-linux".to_string(),
        harness: HarnessId::Antigravity,
        conversation_id: None,
        title: "排查登录超时".to_string(),
        project_identity_override: Some(proj),
        turns: vec![make_turn(0, TurnRole::User, "排查登录超时与网关抖动", 2)],
        ..Default::default()
    };
    let out2 = ingest_exported_session(&req2, &db_pc2, &cas_pc2, &clock2, &dlp, &policy).unwrap();

    // Distinct UUIDv7 sessions despite identical fallback display_slug == "session"
    assert_ne!(out1.session_id, out2.session_id);
    assert_eq!(
        db_pc1.get_session(out1.session_id).unwrap().unwrap().display_slug,
        "session"
    );
    assert_eq!(
        db_pc2.get_session(out2.session_id).unwrap().unwrap().display_slug,
        "session"
    );

    // Bidirectional HWAL1 sync -> both PCs see BOTH sessions cleanly, 0 collisions!
    sync_pc_to_pc(&db_pc1, &cas_pc1, "pc-1-mac", &db_pc2, &cas_pc2, &clock2, "r2");
    sync_pc_to_pc(&db_pc2, &cas_pc2, "pc-2-linux", &db_pc1, &cas_pc1, &clock1, "r2");

    assert_eq!(db_pc1.count_sessions(None).unwrap(), 2);
    assert_eq!(db_pc2.count_sessions(None).unwrap(), 2);

    // FTS5 trigram search (>= 3 chars) AND short 2-char CJK LIKE fallback both find the exact sessions
    let fts_pay = db_pc1.search_sessions_and_turns("重构支付", 10).unwrap();
    assert!(fts_pay.used_fts5);
    assert_eq!(fts_pay.sessions.len(), 1);
    assert_eq!(fts_pay.sessions[0].session_id, out1.session_id);

    let like_login = db_pc1.search_sessions_and_turns("登录", 10).unwrap();
    assert!(!like_login.used_fts5);
    assert_eq!(like_login.sessions.len(), 1);
    assert_eq!(like_login.sessions[0].session_id, out2.session_id);
}

#[test]
fn acceptance_dual_pc_concurrent_conv123_cross_agent_handoff_and_device_affinity() {
    let tmp = tempfile::tempdir().unwrap();
    let db_pc1 = V2Database::open(tmp.path().join("pc1.db")).unwrap();
    let db_pc2 = V2Database::open(tmp.path().join("pc2.db")).unwrap();
    let cas_pc1 = LocalCasStore::open(tmp.path().join("cas1")).unwrap();
    let cas_pc2 = LocalCasStore::open(tmp.path().join("cas2")).unwrap();
    let clock1 = HlcClock::for_device("pc-1");
    let clock2 = HlcClock::for_device("pc-2");
    let dlp = MockDlpScanner;
    let policy = DlpPolicy::enterprise_default();
    let proj = demo_project_identity();

    // Shared 5-turn prefix of conv-123
    let shared_prefix: Vec<IngestTurn> = (0..5)
        .map(|i| {
            let role = if i % 2 == 0 {
                TurnRole::User
            } else {
                TurnRole::Assistant
            };
            make_turn(i, role, format!("shared prefix turn {i}"), i)
        })
        .collect();

    // PC 1 long task: 5 shared + 45 PC1 turns = 50 turns + native mirror `.db A`
    let mut pc1_turns = shared_prefix.clone();
    for i in 5..50 {
        let role = if i % 2 == 0 {
            TurnRole::User
        } else {
            TurnRole::Assistant
        };
        pc1_turns.push(make_turn(i, role, format!("PC1 long-task turn {i}"), i));
    }
    let db_a_bytes: Vec<u8> = (0..120_000).map(|i| ((i * 31) % 251) as u8).collect();

    let pc1_req = IngestRequest {
        device_id: "pc-1".to_string(),
        harness: HarnessId::Antigravity,
        conversation_id: Some("conv-123".to_string()),
        title: "Long Architecture Refactor".to_string(),
        project_identity_override: Some(proj.clone()),
        turns: pc1_turns.clone(),
        artifacts: vec![IngestArtifact {
            relative_path: ".huma-native/antigravity/conversation.db".to_string(),
            artifact_kind: ArtifactKind::NativeMirror,
            bytes: db_a_bytes.clone(),
            mime_type: Some("application/x-sqlite3".to_string()),
        }],
        context_markdown: Some("# Context from PC1".to_string()),
        snapshot_kind: SnapshotKind::HeadLatest,
        ..Default::default()
    };
    let pc1_out = ingest_exported_session(&pc1_req, &db_pc1, &cas_pc1, &clock1, &dlp, &policy).unwrap();
    assert_eq!(pc1_out.turns_added, 50);
    assert!(pc1_out.native_mirror_captured);

    // Sync PC 1 -> PC 2 via HWAL1
    sync_pc_to_pc(&db_pc1, &cas_pc1, "pc-1", &db_pc2, &cas_pc2, &clock2, "r2");

    // Scenario ②: PC 2 concurrently continues the SAME `conv-123` (5 shared + 5 PC2 turns = 10 turns + `.db B`)
    let mut pc2_turns = shared_prefix.clone();
    for i in 5..10 {
        let role = if i % 2 == 0 {
            TurnRole::User
        } else {
            TurnRole::Assistant
        };
        pc2_turns.push(make_turn(i, role, format!("PC2 concurrent turn {i}"), 100 + i));
    }
    let db_b_bytes: Vec<u8> = (0..95_000).map(|i| ((i * 17 + 7) % 241) as u8).collect();

    let pc2_req = IngestRequest {
        device_id: "pc-2".to_string(),
        harness: HarnessId::Antigravity,
        conversation_id: Some("conv-123".to_string()),
        title: "Long Architecture Refactor".to_string(),
        project_identity_override: Some(proj.clone()),
        turns: pc2_turns.clone(),
        artifacts: vec![IngestArtifact {
            relative_path: ".huma-native/antigravity/conversation.db".to_string(),
            artifact_kind: ArtifactKind::NativeMirror,
            bytes: db_b_bytes.clone(),
            mime_type: Some("application/x-sqlite3".to_string()),
        }],
        context_markdown: Some("# Context from PC2".to_string()),
        snapshot_kind: SnapshotKind::HeadLatest,
        ..Default::default()
    };
    let pc2_out = ingest_exported_session(&pc2_req, &db_pc2, &cas_pc2, &clock2, &dlp, &policy).unwrap();

    // Must converge onto the EXACT SAME session_id, creating an independent concurrent fork head!
    assert_eq!(pc2_out.session_id, pc1_out.session_id);
    assert_ne!(pc2_out.head_id, pc1_out.head_id);
    assert_eq!(pc2_out.forked_from_head_id.as_ref(), Some(&pc1_out.head_id));
    // Shared 5-turn prefix deduplicated on DAG; only PC2's 5 diverged turns added!
    assert_eq!(pc2_out.turns_deduplicated, 5);
    assert_eq!(pc2_out.turns_added, 5);

    // Sync PC 2 -> PC 1
    sync_pc_to_pc(&db_pc2, &cas_pc2, "pc-2", &db_pc1, &cas_pc1, &clock1, "r2");

    let session_id = pc1_out.session_id;
    let heads = db_pc1.list_heads(session_id).unwrap();
    assert_eq!(heads.len(), 2);

    // Verify ZERO turn interleaving and 100% intact `.db A` & `.db B` hydration!
    let hydrated_a = hydrate_head_snapshot(&db_pc1, &cas_pc1, session_id, &pc1_out.head_id).unwrap();
    let hydrated_b = hydrate_head_snapshot(&db_pc1, &cas_pc1, session_id, &pc2_out.head_id).unwrap();
    assert_eq!(hydrated_a.turns.len(), 50);
    assert_eq!(hydrated_b.turns.len(), 10);

    // First 5 turns are shared identical TurnHashes in the causal DAG!
    for (turn_a, turn_b) in hydrated_a.turns[..5].iter().zip(&hydrated_b.turns[..5]) {
        assert_eq!(turn_a.turn_hash, turn_b.turn_hash);
    }
    // Diverged turns have zero cross-contamination
    assert!(hydrated_a.turns[5..].iter().all(|t| t.content.starts_with("PC1 long-task")));
    assert!(hydrated_b.turns[5..].iter().all(|t| t.content.starts_with("PC2 concurrent")));

    // Total unique turns in DB = 5 shared + 45 PC1 + 5 PC2 = 55 (no duplicate prefix nodes!)
    assert_eq!(db_pc1.list_turns_for_session(session_id).unwrap().len(), 55);

    // `.db A` and `.db B` are BOTH 100% bit-for-bit intact!
    let mirror_a = hydrated_a
        .artifacts
        .iter()
        .find(|a| a.artifact_kind == ArtifactKind::NativeMirror)
        .unwrap();
    let mirror_b = hydrated_b
        .artifacts
        .iter()
        .find(|a| a.artifact_kind == ArtifactKind::NativeMirror)
        .unwrap();
    assert_eq!(mirror_a.bytes, db_a_bytes);
    assert_eq!(mirror_b.bytes, db_b_bytes);

    // Scenario ④: Subsequent 20-turn continuations on BOTH PCs -> Device Affinity routes with 0 duplicate forks!
    for i in 50..70 {
        pc1_turns.push(make_turn(i, TurnRole::User, format!("PC1 continuation {i}"), i));
    }
    let pc1_cont = IngestRequest {
        turns: pc1_turns,
        ..pc1_req
    };
    let pc1_out2 =
        ingest_exported_session(&pc1_cont, &db_pc1, &cas_pc1, &clock1, &dlp, &policy).unwrap();
    assert_eq!(pc1_out2.session_id, session_id);
    assert_eq!(pc1_out2.head_id, pc1_out.head_id);
    assert!(!pc1_out2.created_new_head);
    assert_eq!(pc1_out2.turns_added, 20);
    assert_eq!(pc1_out2.turns_deduplicated, 50);

    for i in 10..30 {
        pc2_turns.push(make_turn(i, TurnRole::User, format!("PC2 continuation {i}"), 200 + i));
    }
    let pc2_cont = IngestRequest {
        turns: pc2_turns,
        ..pc2_req
    };
    let pc2_out2 =
        ingest_exported_session(&pc2_cont, &db_pc2, &cas_pc2, &clock2, &dlp, &policy).unwrap();
    assert_eq!(pc2_out2.session_id, session_id);
    assert_eq!(pc2_out2.head_id, pc2_out.head_id);
    assert!(!pc2_out2.created_new_head);
    assert_eq!(pc2_out2.turns_added, 20);
    assert_eq!(pc2_out2.turns_deduplicated, 10);

    sync_pc_to_pc(&db_pc1, &cas_pc1, "pc-1", &db_pc2, &cas_pc2, &clock2, "r2");
    sync_pc_to_pc(&db_pc2, &cas_pc2, "pc-2", &db_pc1, &cas_pc1, &clock1, "r2");

    // Still strictly 2 heads, 0 duplicate forks!
    assert_eq!(db_pc1.list_heads(session_id).unwrap().len(), 2);
    assert_eq!(
        db_pc1
            .get_head_turn_chain(session_id, &pc1_out.head_id)
            .unwrap()
            .len(),
        70
    );
    assert_eq!(
        db_pc1
            .get_head_turn_chain(session_id, &pc2_out.head_id)
            .unwrap()
            .len(),
        30
    );

    // Scenario ③: Cross-agent handoff (Antigravity -> checkout to Claude Code continuation under SAME session_id!)
    let fork_res = create_explicit_fork(
        &ExplicitForkRequest {
            session_id,
            source_head_id: pc1_out.head_id.clone(),
            target_device_id: "pc-1".to_string(),
            target_owner_actor_id: None,
            target_harness: HarnessId::ClaudeCode,
            branch_name: Some("claude-handoff".to_string()),
            fork_reason: ForkReason::CrossHarnessHandoff,
            target_conversation_id: Some("claude-sess-789".to_string()),
            bind_locally: true,
            created_at: None,
        },
        &db_pc1,
        &cas_pc1,
        &clock1,
    )
    .unwrap();
    assert_eq!(fork_res.head.harness, HarnessId::ClaudeCode);
    assert_eq!(
        fork_res.head.forked_from.as_ref().unwrap().reason,
        ForkReason::CrossHarnessHandoff
    );

    // Claude Code starts its own native step_index at 0..3 — must NOT collide with Antigravity's step 0..69!
    let claude_turns = vec![
        make_turn(0, TurnRole::User, "Continue in Claude Code step 0", 500),
        make_turn(1, TurnRole::Assistant, "Claude Code implementation step 1", 501),
        make_turn(2, TurnRole::User, "Claude Code review step 2", 502),
    ];
    let claude_req = IngestRequest {
        device_id: "pc-1".to_string(),
        harness: HarnessId::ClaudeCode,
        conversation_id: Some("claude-sess-789".to_string()),
        title: "Long Architecture Refactor".to_string(),
        project_identity_override: Some(proj),
        turns: claude_turns,
        snapshot_kind: SnapshotKind::HeadLatest,
        ..Default::default()
    };
    let claude_out =
        ingest_exported_session(&claude_req, &db_pc1, &cas_pc1, &clock1, &dlp, &policy).unwrap();
    assert_eq!(claude_out.session_id, session_id);
    assert_eq!(claude_out.head_id, fork_res.head.head_id);
    assert_eq!(claude_out.turns_added, 3);
    assert_eq!(claude_out.turns_deduplicated, 0);

    let all_heads = db_pc1.list_heads(session_id).unwrap();
    assert_eq!(all_heads.len(), 3);
    assert!(all_heads.iter().any(|h| h.harness == HarnessId::Antigravity));
    assert!(all_heads.iter().any(|h| h.harness == HarnessId::ClaudeCode));

    // Claude Code head's causal chain has all 70 inherited Antigravity turns + 3 new Claude Code turns = 73!
    let claude_chain = db_pc1
        .get_head_turn_chain(session_id, &fork_res.head.head_id)
        .unwrap();
    assert_eq!(claude_chain.len(), 73);
    assert_eq!(claude_chain[70].source_harness, HarnessId::ClaudeCode);
}

#[test]
fn acceptance_offline_cold_start_deterministic_uuidv7_and_dag_prefix_dedup() {
    let tmp = tempfile::tempdir().unwrap();
    let db_a = V2Database::open(tmp.path().join("a.db")).unwrap();
    let db_b = V2Database::open(tmp.path().join("b.db")).unwrap();
    let cas_a = LocalCasStore::open(tmp.path().join("cas_a")).unwrap();
    let cas_b = LocalCasStore::open(tmp.path().join("cas_b")).unwrap();
    let clock_a = HlcClock::for_device("offline-pc-a");
    let clock_b = HlcClock::for_device("offline-pc-b");
    let dlp = MockDlpScanner;
    let policy = DlpPolicy::enterprise_default();
    let proj = demo_project_identity();

    let shared_prefix: Vec<IngestTurn> = (0..4)
        .map(|i| make_turn(i, TurnRole::User, format!("cold-start prefix {i}"), i))
        .collect();

    let mut turns_a = shared_prefix.clone();
    turns_a.push(make_turn(4, TurnRole::Assistant, "PC-A offline diverged turn", 10));
    turns_a.push(make_turn(5, TurnRole::User, "PC-A offline follow-up", 11));

    let mut turns_b = shared_prefix;
    turns_b.push(make_turn(4, TurnRole::Assistant, "PC-B offline diverged turn", 20));

    // Both PCs ingest completely OFFLINE before ever syncing!
    let out_a = ingest_exported_session(
        &IngestRequest {
            device_id: "offline-pc-a".to_string(),
            harness: HarnessId::Codex,
            conversation_id: Some("conv-offline-99".to_string()),
            title: "Offline Cold Start".to_string(),
            project_identity_override: Some(proj.clone()),
            created_at: "2026-12-03T10:00:00Z".to_string(),
            turns: turns_a,
            ..Default::default()
        },
        &db_a,
        &cas_a,
        &clock_a,
        &dlp,
        &policy,
    )
    .unwrap();

    let out_b = ingest_exported_session(
        &IngestRequest {
            device_id: "offline-pc-b".to_string(),
            harness: HarnessId::Codex,
            conversation_id: Some("conv-offline-99".to_string()),
            title: "Offline Cold Start".to_string(),
            project_identity_override: Some(proj),
            created_at: "2026-12-03T10:00:00Z".to_string(),
            turns: turns_b,
            ..Default::default()
        },
        &db_b,
        &cas_b,
        &clock_b,
        &dlp,
        &policy,
    )
    .unwrap();

    // Deterministic UUIDv7 convergence!
    assert_eq!(out_a.session_id, out_b.session_id);
    assert_ne!(out_a.head_id, out_b.head_id);

    // Bidirectional HWAL1 sync
    sync_pc_to_pc(&db_a, &cas_a, "offline-pc-a", &db_b, &cas_b, &clock_b, "r2");
    sync_pc_to_pc(&db_b, &cas_b, "offline-pc-b", &db_a, &cas_a, &clock_a, "r2");

    // Converged onto 1 session, 2 heads, and 4 shared prefix + 2 PC-A + 1 PC-B = 7 unique turns!
    assert_eq!(db_a.count_sessions(None).unwrap(), 1);
    assert_eq!(db_b.count_sessions(None).unwrap(), 1);
    assert_eq!(db_a.list_heads(out_a.session_id).unwrap().len(), 2);
    assert_eq!(db_b.list_heads(out_a.session_id).unwrap().len(), 2);
    assert_eq!(db_a.list_turns_for_session(out_a.session_id).unwrap().len(), 7);
    assert_eq!(db_b.list_turns_for_session(out_a.session_id).unwrap().len(), 7);

    // Synthesize the two offline-diverged heads into a unified multi-parent head!
    let synth = synthesize_heads(
        &SynthesizeRequest {
            session_id: out_a.session_id,
            source_head_ids: vec![out_a.head_id.clone(), out_b.head_id.clone()],
            device_id: "offline-pc-a".to_string(),
            owner_actor_id: None,
            harness: HarnessId::Codex,
            branch_name: Some("merged-main".to_string()),
            content: "Merged insights from both PC-A and PC-B branches".to_string(),
            note_summary: Some("Synthesis of offline branches".to_string()),
            model: Some("gpt-5".to_string()),
            created_at: None,
            mark_sources_synthesized: true,
        },
        &db_a,
        &cas_a,
        &clock_a,
        &dlp,
        &policy,
    )
    .unwrap();

    assert_eq!(synth.synthesize_turn.turn_type, TurnType::Synthesize);
    assert_eq!(synth.synthesize_turn.parent_turn_ids.len(), 2);
    assert_eq!(
        db_a.get_head(out_a.session_id, &out_a.head_id)
            .unwrap()
            .unwrap()
            .status,
        HeadStatus::Synthesized
    );

    // Walking synthesized head's causal DAG yields all 7 ancestor turns + 1 synthesize turn = 8,
    // with the synthesize turn strictly last!
    let synth_chain = db_a
        .get_head_turn_chain(out_a.session_id, &synth.head.head_id)
        .unwrap();
    assert_eq!(synth_chain.len(), 8);
    assert_eq!(
        synth_chain.last().unwrap().turn_hash,
        synth.synthesize_turn.turn_hash
    );
}

#[test]
fn acceptance_multi_head_restore_anti_overwrite_binding_and_dlp_tiers() {
    let tmp = tempfile::tempdir().unwrap();
    let db = V2Database::open(tmp.path().join("index.db")).unwrap();
    let cas = LocalCasStore::open(tmp.path().join("cas")).unwrap();
    let clock = HlcClock::for_device("pc-1");
    let dlp = MockDlpScanner;
    let proj = demo_project_identity();

    // 1. Enterprise StripMirror policy strips secret-bearing native mirror (0 bytes in CAS)
    let tainted_db = format!("SQLite format 3\0payload {} tail", MockDlpScanner::SECRET_NEEDLE)
        .into_bytes();
    let enterprise = DlpPolicy::enterprise_default();
    let out = ingest_exported_session(
        &IngestRequest {
            device_id: "pc-1".to_string(),
            harness: HarnessId::Antigravity,
            conversation_id: Some("conv-restore".to_string()),
            title: "DLP + Restore Test".to_string(),
            project_identity_override: Some(proj.clone()),
            turns: vec![make_turn(
                0,
                TurnRole::User,
                format!("Here is my key: {}", MockDlpScanner::SECRET_NEEDLE),
                1,
            )],
            artifacts: vec![IngestArtifact {
                relative_path: ".huma-native/antigravity/conversation.db".to_string(),
                artifact_kind: ArtifactKind::NativeMirror,
                bytes: tainted_db.clone(),
                mime_type: Some("application/x-sqlite3".to_string()),
            }],
            snapshot_kind: SnapshotKind::HeadLatest,
            ..Default::default()
        },
        &db,
        &cas,
        &clock,
        &dlp,
        &enterprise,
    )
    .unwrap();

    assert!(out.native_mirror_redacted);
    assert!(!out.native_mirror_captured);
    let hydrated = hydrate_head_snapshot(&db, &cas, out.session_id, &out.head_id).unwrap();
    // Raw secret was deterministically redacted before hashing/storage!
    assert!(!hydrated.turns[0].content.contains(MockDlpScanner::SECRET_NEEDLE));
    assert!(hydrated.turns[0].content.contains("[REDACTED:openai-api-key:"));
    // Native mirror marked StrippedByPolicy with 0 bytes & 0 chunks in CAS
    let stripped_art = hydrated
        .artifacts
        .iter()
        .find(|a| a.artifact_kind == ArtifactKind::NativeMirror)
        .unwrap();
    assert_eq!(stripped_art.dlp_status, DlpStatus::StrippedByPolicy);
    assert!(stripped_art.bytes.is_empty());
    assert!(!stripped_art.hydrated);
    let audits = db.list_dlp_audit_events(out.session_id).unwrap();
    assert!(audits
        .iter()
        .any(|e| e.action_taken == DlpActionTaken::Stripped));
    assert!(audits
        .iter()
        .any(|e| e.action_taken == DlpActionTaken::Redacted));

    // 2. SnapshotKind::Auto skips native mirror capture (ADR-5)
    let auto_out = ingest_exported_session(
        &IngestRequest {
            device_id: "pc-1".to_string(),
            harness: HarnessId::Antigravity,
            conversation_id: Some("conv-restore".to_string()),
            title: "DLP + Restore Test".to_string(),
            project_identity_override: Some(proj.clone()),
            turns: vec![make_turn(1, TurnRole::Assistant, "Clean follow-up", 2)],
            artifacts: vec![IngestArtifact {
                relative_path: ".huma-native/antigravity/conversation.db".to_string(),
                artifact_kind: ArtifactKind::NativeMirror,
                bytes: b"clean binary mirror".to_vec(),
                mime_type: None,
            }],
            snapshot_kind: SnapshotKind::Auto,
            ..Default::default()
        },
        &db,
        &cas,
        &clock,
        &dlp,
        &enterprise,
    )
    .unwrap();
    assert!(!auto_out.native_mirror_captured);
    assert_eq!(auto_out.artifacts_stored, 0);

    // 3. BlockSession returns CoreError::DlpBlocked and persists zero turns/sessions
    let mut strict_policy = DlpPolicy::enterprise_default();
    strict_policy.binary_action = DlpBinaryAction::BlockSession;
    let blocked_err = ingest_exported_session(
        &IngestRequest {
            device_id: "pc-1".to_string(),
            harness: HarnessId::Antigravity,
            conversation_id: Some("conv-blocked".to_string()),
            title: "Blocked Session".to_string(),
            project_identity_override: Some(proj),
            turns: vec![make_turn(0, TurnRole::User, "hello", 3)],
            artifacts: vec![IngestArtifact {
                relative_path: ".huma-native/antigravity/conversation.db".to_string(),
                artifact_kind: ArtifactKind::NativeMirror,
                bytes: tainted_db.clone(),
                mime_type: None,
            }],
            snapshot_kind: SnapshotKind::HeadLatest,
            ..Default::default()
        },
        &db,
        &cas,
        &clock,
        &dlp,
        &strict_policy,
    )
    .unwrap_err();
    assert!(matches!(blocked_err, CoreError::DlpBlocked { .. }));
    assert_eq!(db.count_sessions(None).unwrap(), 1); // Only the first session exists!

    // 4. Personal E2EE AllowWithWarning preserves binary mirror and emits Warned audit
    let personal = DlpPolicy::personal_e2ee_default();
    let fork_b = create_explicit_fork(
        &ExplicitForkRequest {
            session_id: out.session_id,
            source_head_id: out.head_id.clone(),
            target_device_id: "pc-2".to_string(),
            target_owner_actor_id: None,
            target_harness: HarnessId::Antigravity,
            branch_name: Some("pc2-branch".to_string()),
            fork_reason: ForkReason::ManualFork,
            target_conversation_id: Some("conv-restore".to_string()),
            bind_locally: false,
            created_at: None,
        },
        &db,
        &cas,
        &clock,
    )
    .unwrap();

    // 5. Multi-head restore anti-overwrite rule:
    // Head A is already bound to ("antigravity", "conv-restore") -> reuses "conv-restore".
    let head_a = db.get_head(out.session_id, &out.head_id).unwrap().unwrap();
    let res_a =
        resolve_restore_target_conversation_id(&db, HarnessId::Antigravity, &head_a, false)
            .unwrap();
    assert_eq!(res_a.target_conversation_id, "conv-restore");
    assert!(res_a.reused_source_id);

    // Restoring Head B (which ALSO had source_conversation_id = "conv-restore") into the SAME harness
    // MUST NOT overwrite Head A: it derives deterministic UUIDv5(head_b.head_id) and binds it!
    let res_b =
        resolve_restore_target_conversation_id(&db, HarnessId::Antigravity, &fork_b.head, false)
            .unwrap();
    assert!(!res_b.reused_source_id);
    assert_eq!(
        res_b.target_conversation_id,
        derive_fork_conversation_uuid(&fork_b.head.head_id).to_string()
    );
    assert_ne!(res_b.target_conversation_id, res_a.target_conversation_id);
    let binding_b = db
        .find_binding(HarnessId::Antigravity, &res_b.target_conversation_id)
        .unwrap()
        .unwrap();
    assert_eq!(binding_b.head_id, fork_b.head.head_id);

    // 6. Lazy hydration error handling when a chunk is missing locally
    let out_warn = ingest_exported_session(
        &IngestRequest {
            device_id: "pc-2".to_string(),
            harness: HarnessId::Antigravity,
            conversation_id: Some(res_b.target_conversation_id.clone()),
            title: "DLP + Restore Test".to_string(),
            project_identity_override: Some(demo_project_identity()),
            turns: vec![make_turn(2, TurnRole::User, "Personal E2EE mirror", 10)],
            artifacts: vec![IngestArtifact {
                relative_path: ".huma-native/antigravity/conversation.db".to_string(),
                artifact_kind: ArtifactKind::NativeMirror,
                bytes: tainted_db,
                mime_type: None,
            }],
            snapshot_kind: SnapshotKind::HeadLatest,
            ..Default::default()
        },
        &db,
        &cas,
        &clock,
        &dlp,
        &personal,
    )
    .unwrap();
    assert!(out_warn.native_mirror_captured);
    assert!(out_warn.events.iter().any(|e| matches!(
        e,
        HumaEvent::DlpTriggered {
            action: DlpActionTaken::Warned,
            ..
        }
    )));

    // Hydrating against an empty CAS cleanly reports MissingObject { kind: "chunk" }
    let empty_cas = LocalCasStore::open(tmp.path().join("empty_cas")).unwrap();
    let missing_err =
        hydrate_head_snapshot(&db, &empty_cas, out.session_id, &fork_b.head.head_id).unwrap_err();
    assert!(matches!(
        missing_err,
        CoreError::MissingObject { kind: "chunk", .. }
    ));

    // Opt-in lazy inspection succeeds and lists the exact missing chunks
    let partial = hydrate_head_snapshot_with_options(
        &db,
        &empty_cas,
        out.session_id,
        &fork_b.head.head_id,
        HydrateOptions {
            allow_unhydrated_chunks: true,
        },
    )
    .unwrap();
    let mirror = partial
        .artifacts
        .iter()
        .find(|a| a.artifact_kind == ArtifactKind::NativeMirror)
        .unwrap();
    assert!(!mirror.hydrated);
    assert!(!mirror.missing_chunks.is_empty());
}

#[test]
fn regression_auto_snapshot_carries_forward_native_mirror_for_hydration_and_hwal_replay() {
    let tmp = tempfile::tempdir().unwrap();
    let db_pc1 = V2Database::open(tmp.path().join("pc1.db")).unwrap();
    let db_pc2 = V2Database::open(tmp.path().join("pc2.db")).unwrap();
    let cas_pc1 = LocalCasStore::open(tmp.path().join("cas1")).unwrap();
    let cas_pc2 = LocalCasStore::open(tmp.path().join("cas2")).unwrap();
    let clock1 = HlcClock::for_device("pc-1-auto");
    let clock2 = HlcClock::for_device("pc-2-auto");
    let dlp = MockDlpScanner;
    let policy = DlpPolicy::enterprise_default();
    let proj = demo_project_identity();

    // 1. Initial HeadLatest ingest with a multi-chunk `.db` native mirror
    let db_bytes_v1: Vec<u8> = (0..180_000).map(|i| ((i * 29 + 13) % 251) as u8).collect();
    let out_latest = ingest_exported_session(
        &IngestRequest {
            device_id: "pc-1-auto".to_string(),
            harness: HarnessId::Antigravity,
            conversation_id: Some("conv-auto-mirror".to_string()),
            title: "Auto Snapshot Native Mirror Preservation".to_string(),
            project_identity_override: Some(proj.clone()),
            turns: vec![make_turn(0, TurnRole::User, "Initial HeadLatest turn", 1)],
            artifacts: vec![IngestArtifact {
                relative_path: ".huma-native/antigravity/conversation.db".to_string(),
                artifact_kind: ArtifactKind::NativeMirror,
                bytes: db_bytes_v1.clone(),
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

    assert!(out_latest.native_mirror_captured);
    assert_eq!(out_latest.artifacts_stored, 1);
    let snap_latest = db_pc1
        .get_snapshot(&out_latest.snapshot_hash)
        .unwrap()
        .unwrap();
    assert_eq!(snap_latest.artifacts.len(), 1);
    let expected_mirror_entry = snap_latest.artifacts[0].clone();

    // Sync HeadLatest to PC2 first
    sync_pc_to_pc(&db_pc1, &cas_pc1, "pc-1-auto", &db_pc2, &cas_pc2, &clock2, "r2");
    let pc2_head_after_latest = db_pc2
        .get_head(out_latest.session_id, &out_latest.head_id)
        .unwrap()
        .unwrap();
    assert!(pc2_head_after_latest.has_native_mirror);
    assert!(pc2_head_after_latest.native_mirror_hydrated);

    // 2. Follow-up SnapshotKind::Auto ingest with a new turn AND a different `.db` payload in req
    //    (must skip re-chunking/re-hashing the new `.db`, while carrying forward v1's ArtifactEntry!).
    let db_bytes_ignored_by_auto: Vec<u8> = (0..150_000).map(|i| ((i * 7 + 3) % 239) as u8).collect();
    let out_auto1 = ingest_exported_session(
        &IngestRequest {
            device_id: "pc-1-auto".to_string(),
            harness: HarnessId::Antigravity,
            conversation_id: Some("conv-auto-mirror".to_string()),
            title: "Auto Snapshot Native Mirror Preservation".to_string(),
            project_identity_override: Some(proj.clone()),
            turns: vec![
                make_turn(0, TurnRole::User, "Initial HeadLatest turn", 1),
                make_turn(1, TurnRole::Assistant, "Auto follow-up turn 1", 2),
            ],
            artifacts: vec![IngestArtifact {
                relative_path: ".huma-native/antigravity/conversation.db".to_string(),
                artifact_kind: ArtifactKind::NativeMirror,
                bytes: db_bytes_ignored_by_auto,
                mime_type: Some("application/x-sqlite3".to_string()),
            }],
            snapshot_kind: SnapshotKind::Auto,
            ..Default::default()
        },
        &db_pc1,
        &cas_pc1,
        &clock1,
        &dlp,
        &policy,
    )
    .unwrap();

    assert_eq!(out_auto1.session_id, out_latest.session_id);
    assert_eq!(out_auto1.head_id, out_latest.head_id);
    assert_eq!(out_auto1.turns_added, 1);
    assert!(!out_auto1.native_mirror_captured);
    assert!(!out_auto1.native_mirror_redacted);
    assert_eq!(out_auto1.artifacts_stored, 0);

    // Sender head + Auto snapshot carry forward the exact prior NativeMirror metadata without re-chunking
    let pc1_head_after_auto1 = db_pc1
        .get_head(out_latest.session_id, &out_latest.head_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        pc1_head_after_auto1.head_snapshot_hash.as_ref(),
        Some(&out_auto1.snapshot_hash)
    );
    assert!(pc1_head_after_auto1.has_native_mirror);
    assert!(pc1_head_after_auto1.native_mirror_hydrated);
    assert!(!pc1_head_after_auto1.native_mirror_redacted);
    assert_eq!(pc1_head_after_auto1.artifact_count, 1);

    let snap_auto1 = db_pc1
        .get_snapshot(&out_auto1.snapshot_hash)
        .unwrap()
        .unwrap();
    assert_eq!(snap_auto1.snapshot_kind, SnapshotKind::Auto);
    assert_eq!(snap_auto1.artifacts, vec![expected_mirror_entry.clone()]);

    // Sender hydration STILL returns the intact `.db` byte-for-byte!
    let hydrated_pc1 =
        hydrate_head_snapshot(&db_pc1, &cas_pc1, out_latest.session_id, &out_latest.head_id)
            .unwrap();
    assert_eq!(hydrated_pc1.turns.len(), 2);
    let pc1_mirror = hydrated_pc1
        .artifacts
        .iter()
        .find(|a| a.artifact_kind == ArtifactKind::NativeMirror)
        .expect("Auto snapshot must preserve prior NativeMirror for hydration");
    assert!(pc1_mirror.hydrated);
    assert_eq!(pc1_mirror.bytes, db_bytes_v1);

    // 3. Replay Auto HWAL1 onto PC2 -> MUST preserve has_native_mirror = true + intact `.db`!
    let replayed = sync_pc_to_pc(
        &db_pc1,
        &cas_pc1,
        "pc-1-auto",
        &db_pc2,
        &cas_pc2,
        &clock2,
        "r2",
    );
    assert!(replayed >= 1);

    let pc2_head_after_auto1 = db_pc2
        .get_head(out_latest.session_id, &out_latest.head_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        pc2_head_after_auto1.head_snapshot_hash.as_ref(),
        Some(&out_auto1.snapshot_hash)
    );
    assert!(pc2_head_after_auto1.has_native_mirror);
    assert!(pc2_head_after_auto1.native_mirror_hydrated);
    assert!(!pc2_head_after_auto1.native_mirror_redacted);
    assert_eq!(pc2_head_after_auto1.artifact_count, 1);
    assert_eq!(pc2_head_after_auto1.turn_count, 2);

    let hydrated_pc2 =
        hydrate_head_snapshot(&db_pc2, &cas_pc2, out_latest.session_id, &out_latest.head_id)
            .unwrap();
    assert_eq!(hydrated_pc2.turns.len(), 2);
    let pc2_mirror = hydrated_pc2
        .artifacts
        .iter()
        .find(|a| a.artifact_kind == ArtifactKind::NativeMirror)
        .expect("HWAL1 replay of Auto snapshot must retain NativeMirror entry");
    assert!(pc2_mirror.hydrated);
    assert_eq!(pc2_mirror.bytes, db_bytes_v1);

    // 4. Consecutive second Auto snapshot (with empty req.artifacts) also carries forward cleanly
    let out_auto2 = ingest_exported_session(
        &IngestRequest {
            device_id: "pc-1-auto".to_string(),
            harness: HarnessId::Antigravity,
            conversation_id: Some("conv-auto-mirror".to_string()),
            title: "Auto Snapshot Native Mirror Preservation".to_string(),
            project_identity_override: Some(proj),
            turns: vec![
                make_turn(0, TurnRole::User, "Initial HeadLatest turn", 1),
                make_turn(1, TurnRole::Assistant, "Auto follow-up turn 1", 2),
                make_turn(2, TurnRole::User, "Auto follow-up turn 2", 3),
            ],
            artifacts: Vec::new(),
            snapshot_kind: SnapshotKind::Auto,
            ..Default::default()
        },
        &db_pc1,
        &cas_pc1,
        &clock1,
        &dlp,
        &policy,
    )
    .unwrap();
    assert_eq!(out_auto2.turns_added, 1);
    assert_eq!(out_auto2.artifacts_stored, 0);

    sync_pc_to_pc(&db_pc1, &cas_pc1, "pc-1-auto", &db_pc2, &cas_pc2, &clock2, "r2");
    let hydrated_pc2_v2 =
        hydrate_head_snapshot(&db_pc2, &cas_pc2, out_latest.session_id, &out_latest.head_id)
            .unwrap();
    assert_eq!(hydrated_pc2_v2.turns.len(), 3);
    let pc2_mirror_v2 = hydrated_pc2_v2
        .artifacts
        .iter()
        .find(|a| a.artifact_kind == ArtifactKind::NativeMirror)
        .unwrap();
    assert_eq!(pc2_mirror_v2.bytes, db_bytes_v1);
}

// ---------------------------------------------------------------------------
// HWAL1 Round-Trip Replay, OR-Set Tags & ±5m Skew Guard
// ---------------------------------------------------------------------------

#[test]
fn acceptance_hwal1_round_trip_idempotency_and_clock_skew_guard() {
    let tmp = tempfile::tempdir().unwrap();
    let db_a = V2Database::open(tmp.path().join("wal_a.db")).unwrap();
    let db_b = V2Database::open(tmp.path().join("wal_b.db")).unwrap();
    let cas_a = LocalCasStore::open(tmp.path().join("wal_cas_a")).unwrap();
    let cas_b = LocalCasStore::open(tmp.path().join("wal_cas_b")).unwrap();
    let clock_a = HlcClock::for_device("pc-a");
    let clock_b = HlcClock::for_device("pc-b");
    let dlp = MockDlpScanner;
    let policy = DlpPolicy::enterprise_default();

    let out = ingest_exported_session(
        &IngestRequest {
            device_id: "pc-a".to_string(),
            harness: HarnessId::Cursor,
            conversation_id: Some("cursor-conv-1".to_string()),
            title: "HWAL1 Sync Test".to_string(),
            project_identity_override: Some(demo_project_identity()),
            tags: vec!["phase1".to_string(), "sync".to_string()],
            turns: vec![
                make_turn(0, TurnRole::User, "Implement HWAL1 sync", 1),
                make_turn(1, TurnRole::Assistant, "Done with HWAL1", 2),
            ],
            ..Default::default()
        },
        &db_a,
        &cas_a,
        &clock_a,
        &dlp,
        &policy,
    )
    .unwrap();

    // Drain outbox to HWAL1, serialize, deserialize, and apply TWICE (idempotent!)
    let batch = drain_and_mark_outbox_to_hwal(&db_a, "pc-a", "origin", 100)
        .unwrap()
        .expect("expected drained HWAL1 batch");
    let wire = serialize_hwal_segment(&batch.segment).unwrap();
    let decoded = deserialize_hwal_segment(&wire).unwrap();

    // Metadata-only apply (lazy hydration: no packs copied yet)
    let r1 = apply_hwal_segment(&db_b, &decoded, &clock_b).unwrap();
    let r2 = apply_hwal_segment(&db_b, &decoded, &clock_b).unwrap();
    assert_eq!(r1.events_processed, r2.events_processed);
    assert_eq!(
        db_b.list_active_session_tags(out.session_id).unwrap(),
        vec!["phase1", "sync"]
    );
    assert_eq!(db_b.list_heads(out.session_id).unwrap().len(), 1);

    // Now copy packs & replay with CAS -> turns hydrate idempotently
    for ev in &decoded.events {
        if let huma_core::wal::HwalEventPayload::HeadAdvance { pack_hash, .. } = &ev.payload {
            let pack_wire = cas_a.read_pack_wire(pack_hash.as_str()).unwrap().unwrap();
            cas_b.put_pack_wire(pack_hash.as_str(), &pack_wire).unwrap();
        }
    }
    let r3 = apply_hwal_segment_with_cas(&db_b, &decoded, &clock_b, Some(&cas_b)).unwrap();
    assert_eq!(r3.turns_indexed_from_packs, 2);
    let r4 = apply_hwal_segment_with_cas(&db_b, &decoded, &clock_b, Some(&cas_b)).unwrap();
    assert_eq!(r4.turns_indexed_from_packs, 0); // 100% idempotent

    // Clock-skew guard: replaying a segment whose timestamps are > +5m ahead triggers warning & clamp
    let skew_base = 1_733_000_000_000u64;
    let rogue_seg = {
        let mut s = decoded.clone();
        let rogue_hlc = Hlc::new(
            skew_base + MAX_DRIFT_MS + 600_000,
            0,
            Hlc::node_id_from_device("pc-rogue"),
        )
        .unwrap();
        for ev in &mut s.events {
            ev.hlc = rogue_hlc;
        }
        s.hlc_min = rogue_hlc;
        s.hlc_max = rogue_hlc;
        s
    };
    let db_c = V2Database::open_in_memory().unwrap();
    let clock_c = HlcClock::for_device("pc-c");
    let skew_report =
        apply_hwal_segment_with_cas_at(&db_c, &rogue_seg, &clock_c, None, skew_base).unwrap();
    assert!(!skew_report.drift_warnings.is_empty());
    assert!(skew_report
        .emitted_events
        .iter()
        .any(|e| matches!(e, HumaEvent::ClockSkewDetected { .. })));
    let stored_session = db_c.get_session(out.session_id).unwrap().unwrap();
    assert_eq!(stored_session.title_hlc.physical_ms, skew_base + MAX_DRIFT_MS);
}

// ---------------------------------------------------------------------------
// §9 FastCDC Deduplication Rate (> 75% savings on 20 MiB SQLite `.db` w/ 20 appends)
// ---------------------------------------------------------------------------

#[test]
fn acceptance_fastcdc_dedup_20mb_sqlite_20_incremental_appends() {
    let tmp = tempfile::tempdir().unwrap();
    let sqlite_path = tmp.path().join("conversation.db");
    let cas = LocalCasStore::open(tmp.path().join("cas")).unwrap();

    // Build a realistic ~20 MiB SQLite conversation.db with pseudo-random page payloads
    // (incompressible realistic data so FastCDC cut points are genuinely content-defined).
    let conn = Connection::open(&sqlite_path).unwrap();
    conn.execute_batch(
        "PRAGMA page_size = 4096;
         PRAGMA journal_mode = DELETE;
         PRAGMA synchronous = OFF;
         CREATE TABLE turns (
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             role TEXT NOT NULL,
             payload BLOB NOT NULL
         );",
    )
    .unwrap();

    let mut state = 0x1234_5678_9abc_def0u64;
    let mut make_payload = |len: usize| -> Vec<u8> {
        let mut buf = vec![0u8; len];
        for b in &mut buf {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            *b = (state & 0xFF) as u8;
        }
        buf
    };

    // Seed >= 20 MiB (520 rows * 40 KiB = ~20.8 MiB)
    {
        let tx = conn.unchecked_transaction().unwrap();
        let mut stmt = tx
            .prepare("INSERT INTO turns(role, payload) VALUES (?1, ?2)")
            .unwrap();
        for i in 0..520 {
            let role = if i % 2 == 0 { "user" } else { "assistant" };
            let blob = make_payload(40 * 1024);
            stmt.execute(params![role, blob]).unwrap();
        }
        drop(stmt);
        tx.commit().unwrap();
    }

    let base_bytes = fs::read(&sqlite_path).unwrap();
    assert!(
        base_bytes.len() >= 20 * 1024 * 1024,
        "expected >= 20 MiB base DB, got {} bytes",
        base_bytes.len()
    );

    // Baseline ingest of the 20 MiB DB
    let base_receipt = cas.put_blob_chunked_detailed(&base_bytes).unwrap();
    assert!(base_receipt.receipt.chunk_hashes.len() >= 20);

    // Perform 20 incremental appends of realistic conversation turns (~16 KiB each)
    let mut total_full_file_bytes = 0u64;
    let mut total_incremental_new_raw_bytes = 0u64;

    for step in 0..20 {
        let payload = make_payload(16 * 1024);
        conn.execute(
            "INSERT INTO turns(role, payload) VALUES (?1, ?2)",
            params![format!("assistant-{step}"), payload],
        )
        .unwrap();

        let snapshot_bytes = fs::read(&sqlite_path).unwrap();
        total_full_file_bytes += snapshot_bytes.len() as u64;

        let inc = cas.put_blob_chunked_detailed(&snapshot_bytes).unwrap();
        total_incremental_new_raw_bytes += inc.new_raw_bytes;

        // Spot-check bit-for-bit reconstruction on the final snapshot
        if step == 19 {
            let chunk_strs: Vec<String> = inc
                .receipt
                .chunk_hashes
                .iter()
                .map(ToString::to_string)
                .collect();
            let restored = cas.read_blob_from_chunks(&chunk_strs).unwrap().unwrap();
            assert_eq!(restored, snapshot_bytes);
        }
    }

    let incremental_ratio =
        (total_incremental_new_raw_bytes as f64) / (total_full_file_bytes as f64);
    let savings_pct = (1.0 - incremental_ratio) * 100.0;
    println!(
        "[FastCDC 20MiB x 20 appends] full_upload={:.2} MiB, incremental_new={:.2} MiB, ratio={:.2}%, savings={:.2}%",
        total_full_file_bytes as f64 / (1024.0 * 1024.0),
        total_incremental_new_raw_bytes as f64 / (1024.0 * 1024.0),
        incremental_ratio * 100.0,
        savings_pct
    );

    assert!(
        incremental_ratio < 0.25,
        "expected incremental new chunk bytes < 25% (> 75% savings), got {:.2}%",
        incremental_ratio * 100.0
    );
}

// ---------------------------------------------------------------------------
// §9 Performance Smoke Test (runs in regular `cargo test`)
// ---------------------------------------------------------------------------

#[test]
fn acceptance_perf_smoke_1k_sessions_5k_turns() {
    let tmp = tempfile::tempdir().unwrap();
    let db = V2Database::open(tmp.path().join("smoke.db")).unwrap();
    seed_scale_dataset(&db, 1_000, 5);

    let t_list = Instant::now();
    let page = db
        .list_sessions(&SessionListFilter {
            limit: 50,
            ..Default::default()
        })
        .unwrap();
    let list_ms = t_list.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(page.len(), 50);
    assert!(list_ms < 50.0, "smoke list took {list_ms:.2}ms");

    let res_zh = db.search_sessions_and_turns("重构支付", 20).unwrap();
    assert!(res_zh.used_fts5);
    assert!(!res_zh.sessions.is_empty());
    assert!(!res_zh.turns.is_empty());

    let res_en = db.search_sessions_and_turns("FastCDC", 20).unwrap();
    assert!(res_en.used_fts5);
    assert!(!res_en.turns.is_empty());

    let res_short = db.search_sessions_and_turns("支付", 20).unwrap();
    assert!(!res_short.used_fts5);
    assert!(!res_short.sessions.is_empty());
}

// ---------------------------------------------------------------------------
// §9 Full Scale Benchmark: 100,000 Sessions / 1,000,000 Turns (`--release --ignored`)
// ---------------------------------------------------------------------------

#[test]
#[ignore = "100k sessions / 1M turns release benchmark; run with `cargo test --release -p huma-core --test core_acceptance -- --ignored --nocapture`"]
fn bench_100k_sessions_1m_turns() {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("bench_100k_1m.db");
    let db = V2Database::open(&db_path).unwrap();

    let t_seed = Instant::now();
    let (sample_project_id, multi_head_session_id) = seed_scale_dataset(&db, 100_000, 10);
    let seed_secs = t_seed.elapsed().as_secs_f64();

    // Verify exact row counts
    assert_eq!(db.count_sessions(None).unwrap(), 100_000);
    let total_turns: i64 = db
        .with_raw_connection(|conn| {
            let n: i64 = conn.query_row("SELECT COUNT(*) FROM turns", [], |r| r.get(0))?;
            Ok(n)
        })
        .unwrap();
    assert_eq!(total_turns, 1_000_000);

    // Warm SQLite page cache once (representing steady-state Desktop app)
    let _ = db
        .list_sessions(&SessionListFilter {
            limit: 50,
            ..Default::default()
        })
        .unwrap();

    // 1. Paginated global session list (first screen, 50 rows) — target < 10ms
    let t_list = Instant::now();
    let page = db
        .list_sessions(&SessionListFilter {
            limit: 50,
            ..Default::default()
        })
        .unwrap();
    let list_ms = t_list.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(page.len(), 50);

    // 2. Project-scoped paginated session list — target < 10ms
    let t_proj_list = Instant::now();
    let proj_page = db
        .list_sessions(&SessionListFilter {
            project_id: Some(sample_project_id),
            limit: 50,
            ..Default::default()
        })
        .unwrap();
    let proj_list_ms = t_proj_list.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(proj_page.len(), 50);

    // 3. Multi-head tree expansion — target < 10ms
    let t_heads = Instant::now();
    let heads = db.list_heads(multi_head_session_id).unwrap();
    let heads_ms = t_heads.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(heads.len(), 2);

    // 4. FTS5 Trigram Chinese search ("重构支付") — target < 30ms
    let t_zh = Instant::now();
    let zh_res = db.search_sessions_and_turns("重构支付", 20).unwrap();
    let zh_ms = t_zh.elapsed().as_secs_f64() * 1000.0;
    assert!(zh_res.used_fts5);
    assert!(!zh_res.sessions.is_empty());
    assert!(!zh_res.turns.is_empty());

    // 5. FTS5 Trigram English search ("FastCDC") — target < 30ms
    let t_en = Instant::now();
    let en_res = db.search_sessions_and_turns("FastCDC", 20).unwrap();
    let en_ms = t_en.elapsed().as_secs_f64() * 1000.0;
    assert!(en_res.used_fts5);
    assert!(!en_res.turns.is_empty());

    // 6. Short 2-char Chinese LIKE fallback ("支付") — target < 30ms
    let t_short = Instant::now();
    let short_res = db.search_sessions_and_turns("支付", 20).unwrap();
    let short_ms = t_short.elapsed().as_secs_f64() * 1000.0;
    assert!(!short_res.used_fts5);
    assert!(!short_res.sessions.is_empty());
    assert!(!short_res.turns.is_empty());

    println!(
        "\n=== Huma v2 Scale Benchmark (100,000 sessions / 1,000,000 turns) ===\n\
         Seed time                  : {seed_secs:.2}s\n\
         list_sessions (global 50)  : {list_ms:.3} ms (target < 10ms)\n\
         list_sessions (project 50) : {proj_list_ms:.3} ms (target < 10ms)\n\
         list_heads (multi-head)    : {heads_ms:.3} ms (target < 10ms)\n\
         FTS5 Chinese (\"重构支付\") : {zh_ms:.3} ms (target < 30ms, hits={}s/{}t)\n\
         FTS5 English (\"FastCDC\")  : {en_ms:.3} ms (target < 30ms, hits={}s/{}t)\n\
         LIKE 2-char  (\"支付\")     : {short_ms:.3} ms (target < 30ms, hits={}s/{}t)\n",
        zh_res.sessions.len(),
        zh_res.turns.len(),
        en_res.sessions.len(),
        en_res.turns.len(),
        short_res.sessions.len(),
        short_res.turns.len(),
    );

    assert!(
        list_ms < 10.0,
        "list_sessions global exceeded 10ms target: {list_ms:.3}ms"
    );
    assert!(
        proj_list_ms < 10.0,
        "list_sessions project exceeded 10ms target: {proj_list_ms:.3}ms"
    );
    assert!(
        heads_ms < 10.0,
        "list_heads exceeded 10ms target: {heads_ms:.3}ms"
    );
    assert!(
        zh_ms < 30.0,
        "FTS5 Chinese search exceeded 30ms target: {zh_ms:.3}ms"
    );
    assert!(
        en_ms < 30.0,
        "FTS5 English search exceeded 30ms target: {en_ms:.3}ms"
    );
    assert!(
        short_ms < 30.0,
        "2-char CJK LIKE search exceeded 30ms target: {short_ms:.3}ms"
    );
}

/// Fast bulk seeder populating `num_sessions` sessions and `num_sessions * turns_per_session` turns
/// (including FTS5 trigram tables) for scale and smoke testing.
fn seed_scale_dataset(
    db: &V2Database,
    num_sessions: usize,
    turns_per_session: usize,
) -> (ProjectId, SessionId) {
    let clock = HlcClock::for_device("bench-node");
    let project_ids: Vec<ProjectId> = (0..10)
        .map(|i| ProjectId::new(format!("git-{i:016x}")).unwrap())
        .collect();

    for (i, pid) in project_ids.iter().enumerate() {
        let hlc = clock.tick();
        db.upsert_project(&Project {
            project_id: pid.clone(),
            org_id: OrgId::local(),
            name: format!("project-{i}"),
            name_hlc: hlc,
            kind: ProjectKind::Git,
            git_root_commit: None,
            git_remote_url: None,
            harnesses: vec![HarnessId::Antigravity, HarnessId::ClaudeCode],
            created_at: "2026-12-03T00:00:00Z".to_string(),
            updated_hlc: hlc,
        })
        .unwrap();
    }

    let mut multi_head_session_id = SessionId::new_random_v7();
    let node_hex = hex::encode(Hlc::node_id_from_device("bench-node"));
    let base_ts_ms = 1_733_000_000_000u64;

    // Seed inside a single fast transaction (disable FK overhead only? No, keep FK ON for realism!)
    db.with_immediate_tx(|tx| {
        let conn = tx.raw_conn();
        let mut ins_sess = conn.prepare(
            "INSERT INTO sessions (
                session_id, org_id, project_id, display_slug, title, title_hlc,
                origin_harness, origin_conversation_id, origin_device_id,
                visibility, visibility_hlc, archived, archived_hlc, created_at, updated_hlc
             ) VALUES (?1, 'local', ?2, ?3, ?4, ?5, ?6, NULL, 'bench-node', 'private', ?5, 0, ?5, '2026-12-03T00:00:00Z', ?5)",
        )?;
        let mut ins_fts_sess = conn.prepare(
            "INSERT INTO fts_sessions(rowid, session_id, title, display_slug) VALUES (?1, ?2, ?3, ?4)",
        )?;
        let mut ins_head = conn.prepare(
            "INSERT INTO session_heads (
                session_id, head_id, owner_device_id, harness, tip_turn_hash,
                status, turn_count, last_turn_at, updated_hlc
             ) VALUES (?1, ?2, 'bench-node', ?3, ?4, 'active', ?5, '2026-12-03T10:00:00Z', ?6)",
        )?;
        let mut ins_turn = conn.prepare(
            "INSERT INTO turns (
                turn_hash, session_id, seq_hint, step_index, role, turn_type,
                source_harness, source_device, status, content_preview, content_text,
                dlp_redactions, created_at, hlc
             ) VALUES (?1, ?2, ?3, ?4, ?5, 'message', ?6, 'bench-node', 'completed', ?7, ?7, 0, '2026-12-03T10:00:00Z', ?8)",
        )?;
        let mut ins_fts_turn = conn.prepare(
            "INSERT INTO fts_turns(rowid, turn_hash, session_id, content_text) VALUES (?1, ?2, ?3, ?4)",
        )?;

        for s_idx in 0..num_sessions {
            let pid = &project_ids[s_idx % project_ids.len()];
            let sid = SessionId::deterministic_v7(
                base_ts_ms + (s_idx as u64),
                pid,
                HarnessId::Antigravity,
                format!("bench-conv-{s_idx}"),
            );
            let sid_str = sid.to_string();
            let hlc_str = format!("{:012x}-{:04x}-{node_hex}", base_ts_ms + (s_idx as u64), 0u16);

            let is_zh_needle = s_idx % 5_000 == 123 || s_idx == num_sessions - 1;
            let is_en_needle = s_idx % 5_000 == 456 || s_idx == num_sessions - 2;

            let (title, slug) = if is_zh_needle {
                (format!("帮我重构支付模块批次-{s_idx}"), format!("pay-{s_idx}"))
            } else if is_en_needle {
                (
                    format!("Optimize FastCDC pipeline batch {s_idx}"),
                    format!("fastcdc-{s_idx}"),
                )
            } else {
                (
                    format!("Routine workspace task #{s_idx}"),
                    format!("task-{s_idx}"),
                )
            };

            let harness = if s_idx % 2 == 0 {
                HarnessId::Antigravity
            } else {
                HarnessId::ClaudeCode
            };

            ins_sess.execute(params![sid_str, pid.as_str(), slug, title, hlc_str, harness.as_str()])?;
            let sess_rowid = conn.last_insert_rowid();
            ins_fts_sess.execute(params![sess_rowid, sid_str, title, slug])?;

            let mut last_turn_hash = String::new();
            for t_idx in 0..turns_per_session {
                // Fast deterministic 64-hex hash avoiding full JSON serialization overhead for 1M rows
                let turn_hash = format!("{s_idx:016x}{t_idx:016x}0123456789abcdef0123456789abcdef");
                let turn_hlc = format!(
                    "{:012x}-{:04x}-{node_hex}",
                    base_ts_ms + (s_idx as u64),
                    (t_idx + 1) as u16
                );
                let content = if is_zh_needle && t_idx == 0 {
                    format!("会话 {s_idx} 正在重构支付链路与幂等补偿机制，确保零重复扣款")
                } else if is_en_needle && t_idx == 0 {
                    format!("Session {s_idx} benchmarks FastCDC chunk deduplication over SQLite WAL")
                } else {
                    format!("Turn {t_idx} of session {s_idx}: standard conversation log entry")
                };
                let role = if t_idx % 2 == 0 { "user" } else { "assistant" };

                ins_turn.execute(params![
                    turn_hash,
                    sid_str,
                    (t_idx + 1) as i64,
                    t_idx as i64,
                    role,
                    harness.as_str(),
                    content,
                    turn_hlc,
                ])?;
                let turn_rowid = conn.last_insert_rowid();
                ins_fts_turn.execute(params![turn_rowid, turn_hash, sid_str, content])?;
                last_turn_hash = turn_hash;
            }

            let head_main = format!("bench-node:{}:main", harness.as_str());
            ins_head.execute(params![
                sid_str,
                head_main,
                harness.as_str(),
                last_turn_hash,
                turns_per_session as i64,
                hlc_str,
            ])?;

            if s_idx == num_sessions - 1 {
                multi_head_session_id = sid;
                let head_fork = "bench-node-2:claude-code:fork-1";
                ins_head.execute(params![
                    sid_str,
                    head_fork,
                    HarnessId::ClaudeCode.as_str(),
                    last_turn_hash,
                    turns_per_session as i64,
                    hlc_str,
                ])?;
            }
        }

        // Also validate one real hash_turn call so hash_turn stays linked/verified
        let _ = hash_turn(&TurnHashInput {
            session_id: multi_head_session_id,
            parent_turn_ids: vec![],
            step_index: Some(0),
            role: TurnRole::User,
            turn_type: TurnType::Message,
            source_harness: HarnessId::Antigravity,
            content: "bench sanity".to_string(),
            thinking: None,
            tool_calls: vec![],
            created_at: "2026-12-03T00:00:00Z".to_string(),
        })?;

        Ok(())
    })
    .unwrap();

    (project_ids[0].clone(), multi_head_session_id)
}
