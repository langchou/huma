//! Cross-crate end-to-end round-trip tests exercising the full `huma-adapters` <-> `huma-core`
//! pipeline with ZERO mocked core components:
//!
//! `HarnessAdapter::export_session`
//!   -> `exported_session_to_ingest_request`
//!   -> `huma_core::ingest::ingest_exported_session` (`DefaultDlpScanner`, `V2Database`, `LocalCasStore`)
//!   -> `huma_core::ingest::hydrate_head_snapshot`
//!   -> `hydrated_head_data_to_snapshot` / `HydratedHeadSnapshot::try_from`
//!   -> `huma_core::ingest::resolve_restore_target_conversation_id`
//!   -> `HarnessAdapter::restore_head` (including multi-head coexistence & Pi native tree restore!)

use huma_adapters::generic::jsonl_driver::write_jsonl_records;
use huma_adapters::generic::utils::path_to_file_url;
use huma_adapters::tier1::antigravity::proto_wire::{
    bytes_field, encode_proto_fields, string_field, varint_field,
};
use huma_adapters::tier1::claude_code::encode_claude_project_path;
use huma_adapters::tier1::pi::{
    encode_pi_project_path, list_pi_tree_leaf_ids, parse_pi_session_file_at_leaf,
};
use huma_adapters::tier1::{AntigravityAdapter, ClaudeCodeAdapter, PiAdapter};
use huma_adapters::{
    exported_session_to_ingest_request, extract_native_parent_turn_id, extract_native_turn_id,
    extract_session_metadata, extract_session_metadata_from_data, hydrated_head_data_to_snapshot,
    hydrated_head_data_to_snapshot_with_options, AdapterEnv, AdapterError, ExportOptions,
    ExportedSession, HarnessAdapter, HydrateBridgeOptions, HydratedHeadSnapshot,
    IngestBridgeOptions, RestoreMode, RestoreOptions, BRIDGE_SESSION_METADATA_ARTIFACT_PATH,
};
use huma_core::cas::LocalCasStore;
use huma_core::db::V2Database;
use huma_core::dlp::{DefaultDlpScanner, DlpPolicy};
use huma_core::hlc::{HlcClock, MAX_DRIFT_MS};
use huma_core::ids::HarnessId;
use huma_core::ingest::{
    hydrate_head_snapshot, ingest_exported_session, resolve_restore_target_conversation_id,
};
use huma_core::model::{ArtifactKind, DlpStatus, SnapshotKind};
use huma_core::wal::{apply_hwal_segment_with_cas, drain_and_mark_outbox_to_hwal};
use rusqlite::Connection;
use serde_json::json;
use std::collections::BTreeSet;
use std::fs;
use tempfile::TempDir;

// ---------------------------------------------------------------------------
// 1. Claude Code Full Cross-Crate E2E: Export -> Ingest (DLP + CAS + DB) ->
//    Concurrent Multi-Head Fork -> Hydrate -> Bridge -> Non-Colliding Restore
// ---------------------------------------------------------------------------

#[tokio::test]
async fn claude_code_e2e_bridge_ingest_dlp_hydrate_and_multi_head_coexistence() {
    let machine_a = TempDir::new().unwrap();
    let machine_b = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();

    let env_a = AdapterEnv::with_home(machine_a.path()).with_macos(true);
    let env_b = AdapterEnv::with_home(machine_b.path()).with_macos(true);

    let proj_a = machine_a.path().join("code/payment-svc");
    let proj_b = machine_b.path().join("work/payment-svc");
    fs::create_dir_all(&proj_a).unwrap();
    fs::create_dir_all(&proj_b).unwrap();

    let conv_id = "aaaaaaaa-1111-4222-8333-444444444444";
    let encoded_a = encode_claude_project_path(&env_a, &proj_a);
    let claude_file_a = machine_a
        .path()
        .join(".claude/projects")
        .join(&encoded_a)
        .join(format!("{conv_id}.jsonl"));

    // Seed Machine A Claude Code transcript with native uuid/parentUuid + a GitHub token secret
    let leaked_secret = ["ghp", "_0123456789abcdefghijklmnopqrstuvwxyzABCD"].concat();
    write_jsonl_records(
        &claude_file_a,
        &[
            json!({
                "type": "summary",
                "summary": "Payment Engine Migration",
                "sessionId": conv_id,
                "cwd": proj_a.to_string_lossy()
            }),
            json!({
                "type": "user",
                "uuid": "turn-uuid-1",
                "parentUuid": null,
                "sessionId": conv_id,
                "cwd": proj_a.to_string_lossy(),
                "timestamp": "2026-12-01T10:00:00.000Z",
                "message": {
                    "role": "user",
                    "content": format!("Debug auth failure using token {leaked_secret}")
                }
            }),
            json!({
                "type": "assistant",
                "uuid": "turn-uuid-2",
                "parentUuid": "turn-uuid-1",
                "sessionId": conv_id,
                "cwd": proj_a.to_string_lossy(),
                "timestamp": "2026-12-01T10:00:05.000Z",
                "message": {
                    "role": "assistant",
                    "model": "claude-sonnet-4-20250514",
                    "usage": { "input_tokens": 100, "output_tokens": 40, "cache_read_input_tokens": 12 },
                    "content": [
                        { "type": "thinking", "thinking": "Check token rotation and retry backoff." },
                        { "type": "text", "text": "Rotate the compromised token immediately and switch to short-lived credentials." }
                    ]
                }
            }),
        ],
    )
    .unwrap();

    let claude = ClaudeCodeAdapter::new();
    let mut exported_a = claude
        .export_session(
            conv_id,
            &ExportOptions {
                env: Some(env_a.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    // Attach session-level git metadata to verify preservation through the bridge!
    exported_a.code_commit_sha = Some("9f86d081884c7d659a2feaa0c55ad015".to_string());
    exported_a.code_branch = Some("feat/v2-bridge".to_string());

    // Open REAL per-device huma-core V2Databases + shared LocalCasStore + DefaultDlpScanner
    let db_a = V2Database::open(store_dir.path().join("device-a.db")).unwrap();
    let db_b = V2Database::open(store_dir.path().join("device-b.db")).unwrap();
    let cas = LocalCasStore::open(store_dir.path().join("cas")).unwrap();
    let dlp = DefaultDlpScanner::new();
    let dlp_policy = DlpPolicy::default();
    let clock_a = HlcClock::new([0xAA; 8], MAX_DRIFT_MS);
    let clock_b = HlcClock::new([0xBB; 8], MAX_DRIFT_MS);

    let req_a = exported_session_to_ingest_request(
        &exported_a,
        &IngestBridgeOptions::for_device("macbook-a")
            .with_adapter_env(&env_a)
            .with_source_mtime_ms(1_764_583_205_000)
            .with_extra_tags(["payments"]),
    );
    let outcome_a =
        ingest_exported_session(&req_a, &db_a, &cas, &clock_a, &dlp, &dlp_policy).unwrap();
    assert!(outcome_a.created_new_session);
    assert!(outcome_a.created_new_head);
    assert_eq!(outcome_a.turns_added, 2);
    assert!(
        outcome_a.dlp_findings_count >= 1,
        "DefaultDlpScanner must detect and redact leaked GitHub token"
    );

    // Sync Device A's HWAL1 outbox into Device B's DB (simulating real two-device sync)
    let hwal_a = drain_and_mark_outbox_to_hwal(&db_a, "macbook-a", "origin", 100)
        .unwrap()
        .expect("Device A outbox must emit HWAL1 segment");
    apply_hwal_segment_with_cas(&db_b, &hwal_a.segment, &clock_b, Some(&cas)).unwrap();

    // Simulate concurrent edit of the SAME conversation_id on Device B (`linux-b`)
    // (sharing the same 2 root turns + adding a diverged 3rd turn -> Device Affinity forks Head B!)
    let mut exported_b = exported_a.clone();
    exported_b.updated_at = "2026-12-01T10:10:00.000Z".to_string();
    exported_b.turns.push(huma_adapters::ExportedTurn {
        step_index: Some(3),
        role: huma_core::model::TurnRole::User,
        turn_type: huma_core::model::TurnType::Message,
        content: "Add integration test for token expiry on branch B".to_string(),
        thinking: None,
        tool_calls: Vec::new(),
        model: None,
        status: huma_core::model::TurnStatus::Completed,
        usage: None,
        code_provenance: None,
        created_at: "2026-12-01T10:10:00.000Z".to_string(),
        native_turn_id: Some("turn-uuid-3b".to_string()),
        native_parent_turn_id: Some("turn-uuid-2".to_string()),
        metadata: None,
    });

    let req_b = exported_session_to_ingest_request(
        &exported_b,
        &IngestBridgeOptions::for_device("linux-b").with_adapter_env(&env_a),
    );
    let outcome_b =
        ingest_exported_session(&req_b, &db_b, &cas, &clock_b, &dlp, &dlp_policy).unwrap();
    assert_eq!(
        outcome_b.session_id, outcome_a.session_id,
        "Device Affinity must route concurrent same-conversation_id edits to ONE session"
    );
    assert_ne!(
        outcome_b.head_id, outcome_a.head_id,
        "Different devices must create independent sibling heads"
    );
    assert_eq!(outcome_b.turns_deduplicated, 2);
    assert_eq!(outcome_b.turns_added, 1);

    // Hydrate BOTH heads from Device B's V2Database + LocalCasStore
    let hydrated_a_data =
        hydrate_head_snapshot(&db_b, &cas, outcome_a.session_id, &outcome_a.head_id).unwrap();
    let hydrated_b_data =
        hydrate_head_snapshot(&db_b, &cas, outcome_b.session_id, &outcome_b.head_id).unwrap();

    // Verify metadata preservation BEFORE and AFTER bridge conversion
    let meta_from_data = extract_session_metadata_from_data(&hydrated_a_data).unwrap();
    assert_eq!(
        meta_from_data.code_commit_sha.as_deref(),
        Some("9f86d081884c7d659a2feaa0c55ad015")
    );
    assert_eq!(meta_from_data.code_branch.as_deref(), Some("feat/v2-bridge"));
    assert_eq!(
        meta_from_data.workspace_paths,
        vec![proj_a.to_string_lossy().into_owned()]
    );

    let snap_a = HydratedHeadSnapshot::try_from(hydrated_a_data).unwrap();
    let snap_b = hydrated_head_data_to_snapshot(hydrated_b_data, Vec::new()).unwrap();

    // Verify native_turn_id / native_parent_turn_id survived full SQLite + .hpack round-trip!
    assert_eq!(extract_native_turn_id(&snap_a.turns[0]), Some("turn-uuid-1"));
    assert_eq!(extract_native_parent_turn_id(&snap_a.turns[0]), None);
    assert_eq!(extract_native_turn_id(&snap_a.turns[1]), Some("turn-uuid-2"));
    assert_eq!(
        extract_native_parent_turn_id(&snap_a.turns[1]),
        Some("turn-uuid-1")
    );
    assert_eq!(extract_native_turn_id(&snap_b.turns[2]), Some("turn-uuid-3b"));
    assert_eq!(
        extract_native_parent_turn_id(&snap_b.turns[2]),
        Some("turn-uuid-2")
    );

    // Verify DLP redaction persisted in hydrated content
    assert!(
        !snap_a.turns[0].content.contains(&leaked_secret),
        "raw secret must NEVER survive DLP into hydrated snapshot"
    );
    assert!(snap_a.turns[0].content.contains("[REDACTED:"));

    let meta_from_snap = extract_session_metadata(&snap_a).unwrap();
    assert_eq!(meta_from_snap, meta_from_data);
    assert!(snap_a.context_markdown.is_some());

    // Resolve collision-free local conversation IDs on Machine B for BOTH heads!
    // Device B already bound `conv_id` to Head B, so Head B reuses `conv_id` while Head A
    // receives a deterministic collision-free fork UUID!
    let target_b = resolve_restore_target_conversation_id(
        &db_b,
        HarnessId::ClaudeCode,
        &snap_b.head,
        false,
    )
    .unwrap();
    let target_a = resolve_restore_target_conversation_id(
        &db_b,
        HarnessId::ClaudeCode,
        &snap_a.head,
        false,
    )
    .unwrap();
    assert!(target_b.reused_source_id);
    assert_eq!(target_b.target_conversation_id, conv_id);
    assert!(!target_a.reused_source_id);
    assert_ne!(target_b.target_conversation_id, target_a.target_conversation_id);

    // Restore BOTH heads natively into Machine B without collision!
    let restore_a = claude
        .restore_head(
            &snap_a,
            &RestoreOptions {
                env: Some(env_b.clone()),
                target_project_path: Some(proj_b.clone()),
                target_conversation_id: Some(target_a.target_conversation_id.clone()),
                mode: RestoreMode::Native,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let restore_b = claude
        .restore_head(
            &snap_b,
            &RestoreOptions {
                env: Some(env_b.clone()),
                target_project_path: Some(proj_b.clone()),
                target_conversation_id: Some(target_b.target_conversation_id.clone()),
                mode: RestoreMode::Native,
                ..Default::default()
            },
        )
        .await
        .unwrap();

    assert_ne!(restore_a.native_path, restore_b.native_path);
    assert!(restore_a.native_path.as_ref().unwrap().is_file());
    assert!(restore_b.native_path.as_ref().unwrap().is_file());

    // Re-export BOTH restored heads from Machine B to confirm full lossless round-trip!
    let re_export_a = claude
        .export_session(
            &target_a.target_conversation_id,
            &ExportOptions {
                env: Some(env_b.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let re_export_b = claude
        .export_session(
            &target_b.target_conversation_id,
            &ExportOptions {
                env: Some(env_b),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(re_export_a.turns.len(), 2);
    assert_eq!(re_export_b.turns.len(), 3);
    assert!(!re_export_a.turns[0].content.contains(&leaked_secret));
    assert_eq!(
        re_export_b.turns[2].content,
        "Add integration test for token expiry on branch B"
    );
}

// ---------------------------------------------------------------------------
// 2. Pi Multi-Head Native Tree Restore via `hydrated_head_data_to_snapshot`
// ---------------------------------------------------------------------------

#[tokio::test]
async fn pi_multi_head_tree_e2e_via_bridge_additional_heads() {
    let machine_a = TempDir::new().unwrap();
    let machine_b = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();

    let env_a = AdapterEnv::with_home(machine_a.path()).with_macos(true);
    let env_b = AdapterEnv::with_home(machine_b.path()).with_macos(true);
    let proj_a = machine_a.path().join("code/pi-proj");
    let proj_b = machine_b.path().join("code/pi-proj-b");
    fs::create_dir_all(&proj_a).unwrap();
    fs::create_dir_all(&proj_b).unwrap();

    let conv_id = "22222222-3333-4444-8555-666666666666";
    let pi_session_dir = machine_a
        .path()
        .join(".pi/agent/sessions")
        .join(encode_pi_project_path(&env_a, &proj_a));
    let pi_file = pi_session_dir.join(format!("2026-12-01T12-00-00-000Z_{conv_id}.jsonl"));

    write_jsonl_records(
        &pi_file,
        &[
            json!({
                "type": "session",
                "version": 3,
                "id": conv_id,
                "timestamp": "2026-12-01T12:00:00.000Z",
                "cwd": proj_a.to_string_lossy()
            }),
            json!({
                "type": "message",
                "id": "pi-n1",
                "parentId": null,
                "timestamp": "2026-12-01T12:00:01.000Z",
                "message": { "role": "user", "content": "Design multi-head tree bridge" }
            }),
            json!({
                "type": "message",
                "id": "pi-n2",
                "parentId": "pi-n1",
                "timestamp": "2026-12-01T12:00:02.000Z",
                "message": { "role": "assistant", "content": "Share common prefix turn hashes." }
            }),
            json!({
                "type": "message",
                "id": "pi-n3a",
                "parentId": "pi-n2",
                "timestamp": "2026-12-01T12:00:05.000Z",
                "message": { "role": "user", "content": "Branch A: optimize SQLite read path" }
            }),
        ],
    )
    .unwrap();

    let pi = PiAdapter::new();
    let exported_a = pi
        .export_session(
            conv_id,
            &ExportOptions {
                env: Some(env_a.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(exported_a.turns.len(), 3);

    // Diverged continuation on a second device sharing turns 1 & 2
    let mut exported_b = exported_a.clone();
    exported_b.turns.pop();
    exported_b.turns.push(huma_adapters::ExportedTurn {
        step_index: Some(3),
        role: huma_core::model::TurnRole::User,
        turn_type: huma_core::model::TurnType::Message,
        content: "Branch B: optimize FastCDC chunking".to_string(),
        thinking: None,
        tool_calls: Vec::new(),
        model: None,
        status: huma_core::model::TurnStatus::Completed,
        usage: None,
        code_provenance: None,
        created_at: "2026-12-01T12:00:09.000Z".to_string(),
        native_turn_id: Some("pi-n3b".to_string()),
        native_parent_turn_id: Some("pi-n2".to_string()),
        metadata: None,
    });

    let db_a = V2Database::open(store_dir.path().join("pi-a.db")).unwrap();
    let db_b = V2Database::open(store_dir.path().join("pi-b.db")).unwrap();
    let cas = LocalCasStore::open(store_dir.path().join("cas")).unwrap();
    let dlp = DefaultDlpScanner::new();
    let policy = DlpPolicy::default();
    let clock_a = HlcClock::new([0xC1; 8], MAX_DRIFT_MS);
    let clock_b = HlcClock::new([0xC2; 8], MAX_DRIFT_MS);

    let out_a = ingest_exported_session(
        &exported_session_to_ingest_request(
            &exported_a,
            &IngestBridgeOptions::for_device("mac-a").with_adapter_env(&env_a),
        ),
        &db_a,
        &cas,
        &clock_a,
        &dlp,
        &policy,
    )
    .unwrap();

    // Sync Mac A -> Mac B via real HWAL1 segment before Mac B ingests its diverged branch
    let hwal_a = drain_and_mark_outbox_to_hwal(&db_a, "mac-a", "origin", 100)
        .unwrap()
        .expect("Mac A must emit HWAL1");
    apply_hwal_segment_with_cas(&db_b, &hwal_a.segment, &clock_b, Some(&cas)).unwrap();

    let out_b = ingest_exported_session(
        &exported_session_to_ingest_request(
            &exported_b,
            &IngestBridgeOptions::for_device("mac-b").with_adapter_env(&env_a),
        ),
        &db_b,
        &cas,
        &clock_b,
        &dlp,
        &policy,
    )
    .unwrap();
    assert_eq!(out_a.session_id, out_b.session_id);
    assert_ne!(out_a.head_id, out_b.head_id);

    let data_a = hydrate_head_snapshot(&db_b, &cas, out_a.session_id, &out_a.head_id).unwrap();
    let data_b = hydrate_head_snapshot(&db_b, &cas, out_b.session_id, &out_b.head_id).unwrap();

    // Pass primary head AND sibling head (plus a duplicate of primary to verify deduplication!)
    let snap =
        hydrated_head_data_to_snapshot(data_a.clone(), vec![data_a, data_b]).unwrap();
    assert_eq!(snap.extra_heads.len(), 1);

    let restored = pi
        .restore_head(
            &snap,
            &RestoreOptions {
                env: Some(env_b.clone()),
                target_project_path: Some(proj_b),
                mode: RestoreMode::Native,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let tree_path = restored.native_path.unwrap();
    let leaves = list_pi_tree_leaf_ids(&tree_path).unwrap();
    assert_eq!(
        leaves.len(),
        2,
        "Pi multi-head restore must emit 2 sibling leaves inside ONE tree JSONL file"
    );

    let mut tips = BTreeSet::new();
    for leaf in &leaves {
        let walked = parse_pi_session_file_at_leaf(
            &tree_path,
            Some(leaf),
            &ExportOptions {
                env: Some(env_b.clone()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(walked.turns.len(), 3);
        assert_eq!(walked.turns[0].content, "Design multi-head tree bridge");
        assert_eq!(walked.turns[1].content, "Share common prefix turn hashes.");
        tips.insert(walked.turns[2].content.clone());
    }
    assert_eq!(
        tips,
        BTreeSet::from([
            "Branch A: optimize SQLite read path".to_string(),
            "Branch B: optimize FastCDC chunking".to_string(),
        ])
    );
}

// ---------------------------------------------------------------------------
// 3. Antigravity Native Mirror + Artifact Summary + Edge Cases (Zero-Turn,
//    Missing Snapshot, Mismatched Session, Stripped/Unhydrated Mirror Fallback)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn antigravity_native_mirror_and_bridge_edge_cases_e2e() {
    let machine_a = TempDir::new().unwrap();
    let machine_b = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();

    let env_a = AdapterEnv::with_home(machine_a.path()).with_macos(true);
    let env_b = AdapterEnv::with_home(machine_b.path()).with_macos(true);
    let agy_a = machine_a.path().join(".gemini/antigravity");
    let proj_a = machine_a.path().join("code/agy-app");
    let proj_b = machine_b.path().join("code/agy-app-b");
    fs::create_dir_all(&proj_a).unwrap();
    fs::create_dir_all(&proj_b).unwrap();
    fs::create_dir_all(agy_a.join("conversations")).unwrap();

    let conv_id = "33333333-4444-4555-8666-777777777777";
    let proj_a_uri = path_to_file_url(&proj_a);

    // Seed Antigravity conversation DB + summary DB + user artifact with sidecar summary + transcript
    {
        let conv_db = Connection::open(agy_a.join(format!("conversations/{conv_id}.db"))).unwrap();
        conv_db
            .execute_batch(
                "CREATE TABLE trajectory_meta (trajectory_id TEXT PRIMARY KEY, cascade_id TEXT);
                 CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type TEXT, status TEXT, step_payload BLOB);
                 CREATE TABLE trajectory_metadata_blob (id TEXT PRIMARY KEY DEFAULT 'main', data BLOB);",
            )
            .unwrap();
        conv_db
            .execute(
                "INSERT INTO trajectory_meta VALUES (?1, ?1)",
                [conv_id],
            )
            .unwrap();
        conv_db
            .execute(
                "INSERT INTO steps VALUES (0, 'USER_INPUT', 'DONE', ?1)",
                [b"bridge-step".as_slice()],
            )
            .unwrap();
        let meta_blob = encode_proto_fields(&[
            string_field(6, conv_id),
            string_field(7, &proj_a_uri),
            bytes_field(15, b"opaque-meta".to_vec()),
            string_field(18, "proj-a-id"),
            varint_field(25, 1),
        ])
        .unwrap();
        conv_db
            .execute(
                "INSERT INTO trajectory_metadata_blob VALUES ('main', ?1)",
                [&meta_blob],
            )
            .unwrap();

        let sum_db = Connection::open(agy_a.join("conversation_summaries.db")).unwrap();
        sum_db
            .execute_batch(
                "CREATE TABLE conversation_summaries (
                    conversation_id TEXT PRIMARY KEY,
                    title TEXT,
                    preview TEXT,
                    step_count INTEGER,
                    last_modified_time DATETIME,
                    workspace_uris TEXT,
                    status TEXT,
                    source TEXT,
                    project_id TEXT,
                    agent_name TEXT,
                    parent_conversation_id TEXT,
                    nesting_depth INTEGER,
                    app_data_dir TEXT,
                    raw_summary BLOB
                );",
            )
            .unwrap();
        sum_db
            .execute(
                "INSERT INTO conversation_summaries VALUES (?1, 'Antigravity Bridge', 'preview', 2, '2026-12-01 14:00:00.000+00:00', ?2, 'CASCADE_RUN_STATUS_IDLE', '', 'proj-a-id', '', '', 0, 'antigravity', NULL)",
                (conv_id, serde_json::to_string(&[&proj_a_uri]).unwrap()),
            )
            .unwrap();
    }

    let brain_dir = agy_a.join("brain").join(conv_id);
    fs::create_dir_all(brain_dir.join(".system_generated/logs")).unwrap();
    fs::write(
        brain_dir.join(".system_generated/logs/transcript.jsonl"),
        format!(
            "{}\n",
            json!({
                "step_index": 0,
                "source": "USER_EXPLICIT",
                "type": "USER_INPUT",
                "created_at": "2026-12-01T14:00:00.000Z",
                "content": "<USER_REQUEST>\nVerify Antigravity native mirror round-trip\n</USER_REQUEST>"
            })
        ),
    )
    .unwrap();
    fs::write(brain_dir.join("design.md"), "# Design\nFastCDC + CAS.\n").unwrap();
    fs::write(
        brain_dir.join("design.md.metadata.json"),
        r#"{"summary":"Core storage design doc"}"#,
    )
    .unwrap();

    let agy = AntigravityAdapter::new();
    let exported = agy
        .export_session(
            conv_id,
            &ExportOptions {
                env: Some(env_a.clone()),
                include_native_mirror: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let db = V2Database::open(store_dir.path().join("index.db")).unwrap();
    let cas = LocalCasStore::open(store_dir.path().join("cas")).unwrap();
    let dlp = DefaultDlpScanner::new();
    let policy = DlpPolicy::default();
    let clock = HlcClock::new([0xDD; 8], MAX_DRIFT_MS);

    let req = exported_session_to_ingest_request(
        &exported,
        &IngestBridgeOptions::for_device("mac-agy")
            .with_adapter_env(&env_a)
            .with_snapshot_kind(SnapshotKind::HeadLatest),
    );
    let outcome = ingest_exported_session(&req, &db, &cas, &clock, &dlp, &policy).unwrap();
    assert!(outcome.native_mirror_captured);

    let hydrated = hydrate_head_snapshot(&db, &cas, outcome.session_id, &outcome.head_id).unwrap();
    let snap = hydrated_head_data_to_snapshot(hydrated.clone(), Vec::new()).unwrap();

    // Artifact summaries preserved in session metadata!
    let sess_meta = extract_session_metadata(&snap).unwrap();
    assert_eq!(
        sess_meta.artifact_summaries.get("design.md").map(String::as_str),
        Some("Core storage design doc")
    );

    // Restore natively onto Machine B!
    let res = agy
        .restore_head(
            &snap,
            &RestoreOptions {
                env: Some(env_b.clone()),
                target_project_path: Some(proj_b.clone()),
                mode: RestoreMode::Auto,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(res.mode, RestoreMode::Native);
    assert!(res.native_path.as_ref().unwrap().is_file());
    assert!(machine_b
        .path()
        .join(format!(".gemini/antigravity/brain/{conv_id}/design.md"))
        .is_file());

    // Edge case A: Stripped/unhydrated native mirror artifact is filtered out by default so
    // `RestoreMode::Auto` degrades cleanly to `RestoreMode::Handoff` instead of crashing!
    let mut stripped_data = hydrated.clone();
    for art in &mut stripped_data.artifacts {
        if art.artifact_kind == ArtifactKind::NativeMirror {
            art.hydrated = false;
            art.dlp_status = DlpStatus::StrippedByPolicy;
            art.bytes.clear();
        }
    }
    let stripped_snap = hydrated_head_data_to_snapshot(stripped_data.clone(), Vec::new()).unwrap();
    assert!(
        !stripped_snap
            .artifacts
            .iter()
            .any(|a| a.artifact_kind == ArtifactKind::NativeMirror),
        "stripped/unhydrated mirrors must be filtered by default"
    );
    let fallback_res = agy
        .restore_head(
            &stripped_snap,
            &RestoreOptions {
                env: Some(env_b.clone()),
                target_project_path: Some(proj_b),
                mode: RestoreMode::Auto,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(fallback_res.mode, RestoreMode::Handoff);
    assert!(fallback_res.handoff_path.unwrap().is_file());

    // Opt-in `include_unhydrated_artifacts: true` retains placeholder artifacts
    let raw_snap = hydrated_head_data_to_snapshot_with_options(
        stripped_data,
        HydrateBridgeOptions::default().with_include_unhydrated_artifacts(true),
    )
    .unwrap();
    assert!(raw_snap
        .artifacts
        .iter()
        .any(|a| a.artifact_kind == ArtifactKind::NativeMirror));

    // Edge case B: `snapshot: None` returns `AdapterError::RestoreFailed`
    let mut no_snap_data = hydrated.clone();
    no_snap_data.snapshot = None;
    assert!(matches!(
        HydratedHeadSnapshot::try_from(no_snap_data).unwrap_err(),
        AdapterError::RestoreFailed { .. }
    ));

    // Edge case C: Zero-turn session preserves `ExportedSessionMetadata` via internal context artifact
    let zero_turn_exported = ExportedSession {
        harness: HarnessId::Manual,
        conversation_id: "zero-turn-conv".to_string(),
        title: "Zero Turn Session".to_string(),
        project_path: Some(proj_a.to_string_lossy().into_owned()),
        workspace_paths: vec![proj_a.to_string_lossy().into_owned()],
        code_commit_sha: Some("0123456789abcdef".to_string()),
        code_branch: Some("main".to_string()),
        tags: vec!["empty".to_string()],
        created_at: "2026-12-01T15:00:00.000Z".to_string(),
        updated_at: "2026-12-01T15:00:00.000Z".to_string(),
        turns: Vec::new(),
        artifacts: Vec::new(),
        context_markdown: Some("# Empty Session Context\n".to_string()),
        metadata: Some(json!({ "origin": "zero-turn-test" })),
    };
    let zt_req = exported_session_to_ingest_request(
        &zero_turn_exported,
        &IngestBridgeOptions::for_device("mac-zt").with_adapter_env(&env_a),
    );
    assert!(zt_req
        .artifacts
        .iter()
        .any(|a| a.relative_path == BRIDGE_SESSION_METADATA_ARTIFACT_PATH));
    let zt_out = ingest_exported_session(&zt_req, &db, &cas, &clock, &dlp, &policy).unwrap();
    let zt_hydrated = hydrate_head_snapshot(&db, &cas, zt_out.session_id, &zt_out.head_id).unwrap();
    let zt_snap = HydratedHeadSnapshot::try_from(zt_hydrated.clone()).unwrap();
    let zt_meta = extract_session_metadata(&zt_snap).unwrap();
    assert_eq!(zt_meta.code_commit_sha.as_deref(), Some("0123456789abcdef"));
    assert_eq!(zt_meta.code_branch.as_deref(), Some("main"));
    assert_eq!(zt_meta.metadata, Some(json!({ "origin": "zero-turn-test" })));

    // Edge case D: Mismatched `session_id` in `additional_heads` returns `AdapterError::RestoreFailed`
    assert!(matches!(
        hydrated_head_data_to_snapshot(hydrated, vec![zt_hydrated]).unwrap_err(),
        AdapterError::RestoreFailed { .. }
    ));
}

#[tokio::test]
async fn strip_usage_restore_omits_usage_from_claude_and_pi_jsonl_while_keeping_db_usage() {
    use huma_core::ingest::{IngestRequest, IngestTurn};
    use huma_core::model::{TokenUsage, TurnRole, TurnStatus, TurnType};

    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let proj_dir = home.join("code").join("demo");
    fs::create_dir_all(&proj_dir).unwrap();
    fs::create_dir_all(home.join(".claude").join("projects")).unwrap();
    fs::create_dir_all(home.join(".pi").join("agent").join("sessions")).unwrap();

    let db = V2Database::open(tmp.path().join("index.db")).unwrap();
    let cas = LocalCasStore::open(tmp.path().join("objects")).unwrap();
    let clock = HlcClock::new([0x12; 8], MAX_DRIFT_MS);
    let dlp = DefaultDlpScanner::new();
    let policy = DlpPolicy::personal_e2ee_default();

    let outcome = ingest_exported_session(
        &IngestRequest {
            device_id: "remote-work-mac".to_string(),
            harness: HarnessId::Antigravity,
            conversation_id: Some("77777777-7777-4777-8777-777777777701".to_string()),
            title: "Large Cached Session".to_string(),
            project_path: Some(proj_dir.to_string_lossy().into_owned()),
            created_at: "2026-12-01T02:45:00.000Z".to_string(),
            updated_at: "2026-12-01T02:45:10.000Z".to_string(),
            turns: vec![
                IngestTurn {
                    step_index: Some(0),
                    role: TurnRole::User,
                    turn_type: TurnType::Message,
                    content: "Inspect sync engine".to_string(),
                    thinking: None,
                    tool_calls: Vec::new(),
                    model: None,
                    status: TurnStatus::Completed,
                    usage: None,
                    code_provenance: None,
                    created_at: "2026-12-01T02:45:00.000Z".to_string(),
                    metadata: None,
                },
                IngestTurn {
                    step_index: Some(1),
                    role: TurnRole::Assistant,
                    turn_type: TurnType::Message,
                    content: "Sync engine looks healthy.".to_string(),
                    thinking: None,
                    tool_calls: Vec::new(),
                    model: Some("gemini-4-neon-xhigh".to_string()),
                    status: TurnStatus::Completed,
                    usage: Some(TokenUsage {
                        input_tokens: Some(27_171_447),
                        output_tokens: Some(4_965_400),
                        cache_read_tokens: Some(789_511_604),
                        total_tokens: Some(821_648_451),
                    }),
                    code_provenance: None,
                    created_at: "2026-12-01T02:45:10.000Z".to_string(),
                    metadata: None,
                },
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

    let hydrated = hydrate_head_snapshot(&db, &cas, outcome.session_id, &outcome.head_id).unwrap();
    let stripped = hydrated_head_data_to_snapshot_with_options(
        hydrated,
        HydrateBridgeOptions::default().with_strip_usage(true),
    )
    .unwrap();

    let env = AdapterEnv::with_home(&home);
    let cc_res = ClaudeCodeAdapter::new()
        .restore_head(
            &stripped,
            &RestoreOptions {
                env: Some(env.clone()),
                target_project_path: Some(proj_dir.clone()),
                target_conversation_id: Some("88888888-8888-5888-8888-888888888801".to_string()),
                mode: RestoreMode::Native,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let pi_res = PiAdapter::new()
        .restore_head(
            &stripped,
            &RestoreOptions {
                env: Some(env),
                target_project_path: Some(proj_dir),
                target_conversation_id: Some("88888888-8888-5888-8888-888888888802".to_string()),
                mode: RestoreMode::Native,
                ..Default::default()
            },
        )
        .await
        .unwrap();

    for path in [cc_res.native_path.unwrap(), pi_res.native_path.unwrap()] {
        let raw = fs::read_to_string(&path).unwrap();
        assert!(raw.contains("Sync engine looks healthy."));
        assert!(
            !raw.contains("\"usage\""),
            "mirrored file {} must omit usage:\n{raw}",
            path.display()
        );
        assert!(!raw.contains("789511604"));
        assert!(!raw.contains("27171447"));
    }

    // Original usage remains intact in Huma's SQLite index.
    let stored_turns = db.list_turns_for_session(outcome.session_id).unwrap();
    let asst = stored_turns
        .iter()
        .find(|t| t.role == TurnRole::Assistant)
        .unwrap();
    let usage = asst.usage.as_ref().unwrap();
    assert_eq!(usage.input_tokens, Some(27_171_447));
    assert_eq!(usage.output_tokens, Some(4_965_400));
    assert_eq!(usage.cache_read_tokens, Some(789_511_604));
}
