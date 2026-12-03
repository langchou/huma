//! Golden regression & multi-head coexistence test suite for Generic Drivers and
//! Tier 1 Group A Flagship Adapters (#1–#5):
//! - `antigravity`
//! - `agy-cli`
//! - `claude-code`
//! - `codex`
//! - `gemini-cli`

use huma_adapters::generic::handoff::{create_handoff_restore, materialize_handoff_bundle};
use huma_adapters::generic::jsonl_driver::{
    write_jsonl_records, JsonlDriverConfig, JsonlSessionDriver,
};
use huma_adapters::generic::sqlite_driver::{
    is_valid_sqlite_bytes, list_sqlite_columns, open_readonly_with_wal_fallback,
    snapshot_sqlite_db_bytes, SqliteDriverConfig, SqliteSessionDriver,
};
use huma_adapters::generic::utils::{
    canonicalize_path, path_to_file_url, paths_match_project,
};
use huma_adapters::tier1::antigravity::native_mirror::{
    detect_running_antigravity_language_server, resolve_antigravity_machine_project_id,
    AGY_CLI_NATIVE_DB_KEY, ANTIGRAVITY_NATIVE_ANNOTATIONS_KEY, ANTIGRAVITY_NATIVE_DB_KEY,
    ANTIGRAVITY_NATIVE_PB_KEY, ANTIGRAVITY_NATIVE_RAW_SUMMARY_KEY, ANTIGRAVITY_NATIVE_SUMMARY_KEY,
    ANTIGRAVITY_NATIVE_TRANSCRIPT_FULL_KEY, ANTIGRAVITY_NATIVE_TRANSCRIPT_KEY,
    CLI_SUMMARIES_PROTO_FILENAME, DESKTOP_SUMMARIES_PROTO_FILENAME,
};
use huma_adapters::tier1::antigravity::proto_wire::{
    bytes_field, encode_proto_fields, extract_raw_summary_from_summaries_proto,
    list_summaries_state_conversation_ids, parse_proto_fields, read_bytes_field,
    read_string_field, read_varint_field, string_field, upsert_summaries_state_proto, varint_field,
    UpsertSummariesStateEntry,
};
use huma_adapters::tier1::claude_code::encode_claude_project_path;
use huma_adapters::tier1::{
    register_tier1_group_a, AgyCliAdapter, AntigravityAdapter, ClaudeCodeAdapter, CodexAdapter,
    GeminiCliAdapter,
};
use huma_adapters::{
    AdapterEnv, AdapterError, AdapterRegistry, ExportOptions, ExportedSession, HarnessAdapter,
    HydratedArtifact, HydratedHeadSnapshot, ListFilter, RestoreMode, RestoreOptions,
};
use huma_core::hlc::Hlc;
use huma_core::ids::{
    derive_fork_conversation_uuid, ContentHash, HarnessId, HeadId, OrgId, ProjectId, SessionId,
};
use huma_core::model::{
    ArtifactKind, DlpStatus, HeadStatus, Session, SessionHead, SessionVisibility, SnapshotKind,
    SnapshotObject, TurnObject, TurnRole, TurnType,
};
use rusqlite::Connection;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::Path;
use tempfile::TempDir;

// ---------------------------------------------------------------------------
// Shared Test Helpers
// ---------------------------------------------------------------------------

fn hash_bytes(bytes: &[u8]) -> ContentHash {
    let digest = Sha256::digest(bytes);
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&digest);
    ContentHash::from_bytes(arr)
}

fn exported_to_hydrated_snapshot(
    exported: &ExportedSession,
    head_branch: &str,
    device_id: &str,
) -> HydratedHeadSnapshot {
    let hlc = Hlc {
        physical_ms: 1_764_560_000_000,
        logical: 1,
        node_id: [0x11; 8],
    };
    let project_id = ProjectId::new("dir-0123456789abcdef").unwrap();
    let session_id = SessionId::deterministic_v7(
        1_764_560_000_000,
        &project_id,
        exported.harness,
        &exported.conversation_id,
    );
    let head_id = HeadId::new(device_id, exported.harness, head_branch);

    let mut turns = Vec::new();
    let mut prev_hash: Option<ContentHash> = None;
    for (idx, t) in exported.turns.iter().enumerate() {
        let th = hash_bytes(format!("{}:{idx}:{}", exported.conversation_id, t.content).as_bytes());
        turns.push(TurnObject {
            turn_hash: th.clone(),
            session_id,
            parent_turn_ids: prev_hash.iter().cloned().collect(),
            seq_hint: (idx as u64) + 1,
            step_index: t.step_index,
            role: t.role,
            turn_type: t.turn_type,
            source_harness: exported.harness,
            source_device: device_id.to_string(),
            model: t.model.clone(),
            status: t.status,
            code_provenance: t.code_provenance.clone(),
            usage: t.usage.clone(),
            content: t.content.clone(),
            thinking: t.thinking.clone(),
            tool_calls: t.tool_calls.clone(),
            pack_hash: None,
            dlp_redactions: 0,
            created_at: t.created_at.clone(),
            hlc,
            metadata: t.metadata.clone(),
        });
        prev_hash = Some(th);
    }

    let artifacts: Vec<HydratedArtifact> = exported
        .artifacts
        .iter()
        .map(|a| HydratedArtifact {
            relative_path: a.relative_path.clone(),
            artifact_kind: a.artifact_kind,
            content_sha256: hash_bytes(&a.bytes),
            bytes: a.bytes.clone(),
            mime_type: a.mime_type.clone(),
            dlp_status: DlpStatus::Clean,
        })
        .collect();

    let snapshot_hash = hash_bytes(
        format!("snap:{}:{}:{}", exported.conversation_id, head_branch, turns.len()).as_bytes(),
    );
    let session = Session {
        session_id,
        org_id: OrgId::local(),
        project_id,
        display_slug: format!("slug-{head_branch}"),
        title: exported.title.clone(),
        title_hlc: hlc,
        origin_harness: exported.harness,
        origin_conversation_id: Some(exported.conversation_id.clone()),
        origin_device_id: device_id.to_string(),
        visibility: SessionVisibility::Private,
        visibility_hlc: hlc,
        archived: false,
        archived_hlc: hlc,
        created_at: exported.created_at.clone(),
        updated_hlc: hlc,
    };
    let head = SessionHead {
        session_id,
        head_id: head_id.clone(),
        owner_device_id: device_id.to_string(),
        owner_actor_id: None,
        harness: exported.harness,
        source_conversation_id: Some(exported.conversation_id.clone()),
        head_snapshot_hash: Some(snapshot_hash.clone()),
        tip_turn_hash: prev_hash.clone(),
        forked_from: None,
        status: HeadStatus::Active,
        turn_count: turns.len() as u64,
        artifact_count: artifacts.len() as u64,
        has_native_mirror: artifacts
            .iter()
            .any(|a| a.artifact_kind == ArtifactKind::NativeMirror),
        native_mirror_hydrated: true,
        native_mirror_redacted: false,
        last_turn_at: turns.last().map(|t| t.created_at.clone()),
        updated_hlc: hlc,
    };
    let snapshot = SnapshotObject {
        snapshot_hash,
        session_id,
        head_id,
        parent_snapshot_hash: None,
        tip_turn_hash: prev_hash,
        snapshot_kind: SnapshotKind::HeadLatest,
        checkpoint_name: None,
        context_blob_sha256: None,
        artifacts: Vec::new(),
        pack_hash: None,
        created_at: exported.updated_at.clone(),
        hlc,
    };

    HydratedHeadSnapshot {
        session,
        head,
        snapshot,
        turns,
        artifacts,
        context_markdown: exported.context_markdown.clone(),
        extra_heads: Vec::new(),
    }
}

/// Creates a realistic Antigravity WAL-mode conversation SQLite DB (`trajectory_meta`, `steps`,
/// `trajectory_metadata_blob`) leaving uncommitted WAL rows in `-wal` to test live WAL snapshots.
fn create_wal_antigravity_conv_db(
    db_path: &Path,
    conv_id: &str,
    workspace_uri: &str,
    project_id: &str,
    extra_step_label: &str,
) -> Connection {
    fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    let conn = Connection::open(db_path).unwrap();
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA wal_autocheckpoint = 0;
         CREATE TABLE trajectory_meta (
             trajectory_id TEXT PRIMARY KEY,
             cascade_id TEXT,
             trajectory_type TEXT,
             source TEXT
         );
         CREATE TABLE steps (
             idx INTEGER PRIMARY KEY,
             step_type TEXT,
             status TEXT,
             step_payload BLOB
         );
         CREATE TABLE trajectory_metadata_blob (
             id TEXT PRIMARY KEY DEFAULT 'main',
             data BLOB
         );",
    )
    .unwrap();

    conn.execute(
        "INSERT INTO trajectory_meta (trajectory_id, cascade_id, trajectory_type, source) VALUES (?1, ?2, 'CASCADE', 'DESKTOP')",
        [conv_id, conv_id],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO steps (idx, step_type, status, step_payload) VALUES (0, 'USER_INPUT', 'DONE', ?1)",
        [b"initial-step".as_slice()],
    )
    .unwrap();

    let ws_msg = encode_proto_fields(&[
        string_field(1, workspace_uri),
        string_field(2, workspace_uri),
        bytes_field(3, b"git-repo-meta".to_vec()),
        string_field(4, "feature/v2"),
    ])
    .unwrap();
    let meta_blob = encode_proto_fields(&[
        bytes_field(1, ws_msg),
        string_field(6, conv_id),
        string_field(7, workspace_uri),
        bytes_field(15, b"opaque-secret-payload-15".to_vec()),
        string_field(18, project_id),
        varint_field(25, 1),
    ])
    .unwrap();
    conn.execute(
        "INSERT INTO trajectory_metadata_blob (id, data) VALUES ('main', ?1)",
        [&meta_blob],
    )
    .unwrap();

    // Force an uncheckpointed write that stays in the WAL file while `conn` remains open!
    conn.execute(
        "INSERT INTO steps (idx, step_type, status, step_payload) VALUES (1, 'PLANNER_RESPONSE', 'DONE', ?1)",
        [extra_step_label.as_bytes()],
    )
    .unwrap();

    conn
}

// ---------------------------------------------------------------------------
// 1. Detection, Non-False-Positive & macOS TCC Zero-Syscall Tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn detection_is_hermetic_and_gemini_cli_has_no_false_positive_on_antigravity() {
    let tmp = TempDir::new().unwrap();
    let env = AdapterEnv::with_home(tmp.path()).with_macos(true);

    let mut reg = AdapterRegistry::new();
    register_tier1_group_a(&mut reg);
    assert_eq!(reg.len(), 5);

    // Clean empty home -> all 5 undetected
    let empty_dets = reg.detect_all(&env).await;
    assert!(empty_dets.iter().all(|d| !d.detected));

    // Populate ~/.gemini/antigravity + ~/.gemini/settings.json + empty ~/.gemini/tmp/proj
    fs::create_dir_all(tmp.path().join(".gemini/antigravity/brain")).unwrap();
    fs::write(tmp.path().join(".gemini/settings.json"), r#"{"theme":"dark"}"#).unwrap();
    fs::create_dir_all(tmp.path().join(".gemini/tmp/empty-proj")).unwrap();

    let agy_det = AntigravityAdapter::new().detect(&env).await.unwrap();
    assert!(agy_det.detected);

    // CRITICAL: Gemini CLI MUST NOT false-trigger on ~/.gemini, settings.json, antigravity, or empty tmp/
    let gemini_det = GeminiCliAdapter::new().detect(&env).await.unwrap();
    assert!(
        !gemini_det.detected,
        "GeminiCliAdapter must not false-positive on ~/.gemini/antigravity or empty tmp/"
    );

    // Creating an executable `gemini` binary in a sandboxed PATH dir triggers detection
    let bin_dir = tmp.path().join("sandbox-bin");
    fs::create_dir_all(&bin_dir).unwrap();
    let bin_path = bin_dir.join("gemini");
    fs::write(&bin_path, "#!/bin/sh\necho gemini\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&bin_path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&bin_path, perms).unwrap();
    }
    let env_with_bin = env.clone().with_env("PATH", bin_dir.to_string_lossy());
    let gemini_bin_det = GeminiCliAdapter::new().detect(&env_with_bin).await.unwrap();
    assert!(gemini_bin_det.detected);
}

#[test]
fn tcc_protected_paths_never_touch_filesystem_or_follow_symlinks() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path();
    let env = AdapterEnv::with_home(home).with_macos(true);

    // Create a symlink inside ~/Documents pointing to another directory;
    // a real `canonicalize`/`realpath` syscall WOULD resolve it, whereas our lexical TCC guard
    // MUST return the exact lexical path with ZERO syscalls!
    let real_target = home.join("code/real-project");
    fs::create_dir_all(&real_target).unwrap();
    let docs_dir = home.join("Documents");
    fs::create_dir_all(&docs_dir).unwrap();
    let symlink_in_docs = docs_dir.join("linked-proj");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&real_target, &symlink_in_docs).unwrap();

    assert!(env.is_tcc_protected(&symlink_in_docs));
    let canon = canonicalize_path(&env, &symlink_in_docs);
    // Must stay lexically at ~/Documents/linked-proj (proving realpath was NEVER invoked!)
    assert_eq!(canon, symlink_in_docs);
    assert!(paths_match_project(
        &env,
        &symlink_in_docs.join("sub").to_string_lossy(),
        &symlink_in_docs.to_string_lossy()
    ));

    // Also verify /System/Volumes/Data APFS firmlink variant
    let apfs_variant = format!("/System/Volumes/Data{}/Desktop/demo", home.display());
    assert!(env.is_tcc_protected(&apfs_variant));
}

// ---------------------------------------------------------------------------
// 2. Antigravity (#1): Dual-Channel, WAL Snapshot, Triage, Restore & Multi-Head
// ---------------------------------------------------------------------------

#[tokio::test]
async fn antigravity_end_to_end_wal_triage_dual_channel_and_multi_head_coexistence() {
    let machine_a = TempDir::new().unwrap();
    let env_a = AdapterEnv::with_home(machine_a.path()).with_macos(true);
    let agy_a = machine_a.path().join(".gemini/antigravity");
    let insiders_a = machine_a.path().join(".gemini/antigravity-insiders");
    let proj_a = machine_a.path().join("code/proj-a");
    fs::create_dir_all(&proj_a).unwrap();
    let proj_a_uri = path_to_file_url(&proj_a);

    let conv_id = "11111111-2222-4333-8444-555555555555";
    let subagent_id = "subagent-0001";
    let cli_mirrored_id = "cli-mirrored-0002";

    // Build legacy 12-column conversation_summaries.db on Machine A (plus subagent + RC-5 CLI row)
    fs::create_dir_all(&agy_a).unwrap();
    {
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

        let raw_summary = encode_proto_fields(&[
            string_field(1, "Refactor Payment Engine"),
            varint_field(2, 4),
            string_field(4, conv_id),
            varint_field(5, 2), // RUNNING -> must normalize to 1 (IDLE) on restore!
            varint_field(22, 777),
            string_field(28, "preserve-unknown-28"),
        ])
        .unwrap();

        sum_db
            .execute(
                "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, '', '', 0, 'antigravity', ?10)",
                (
                    conv_id,
                    "Refactor Payment Engine",
                    "Fix lock ordering",
                    4,
                    "2026-12-01 10:00:00.000+00:00",
                    serde_json::to_string(&[&proj_a_uri]).unwrap(),
                    "CASCADE_RUN_STATUS_RUNNING",
                    "",
                    "machine-a-orphaned-uuid",
                    &raw_summary,
                ),
            )
            .unwrap();
        // Subagent row (must be skipped by default)
        sum_db
            .execute(
                "INSERT INTO conversation_summaries VALUES (?1, 'Helper', 'sub', 2, '2026-12-01 10:01:00+00:00', ?2, 'IDLE', '', '', '', ?3, 1, 'antigravity', NULL)",
                (
                    subagent_id,
                    serde_json::to_string(&[&proj_a_uri]).unwrap(),
                    conv_id,
                ),
            )
            .unwrap();
        // RC-5 CLI-origin row without local Desktop files (must be skipped!)
        sum_db
            .execute(
                "INSERT INTO conversation_summaries VALUES (?1, 'CLI Only', 'cli', 3, '2026-12-01 10:02:00+00:00', ?2, 'IDLE', 'CORTEX_TRAJECTORY_SOURCE_CLI', '', '', '', 0, 'antigravity-cli', NULL)",
                (
                    cli_mirrored_id,
                    serde_json::to_string(&[&proj_a_uri]).unwrap(),
                ),
            )
            .unwrap();
    }

    // Create WAL-mode conversation DB and keep handle open so `-wal` stays uncheckpointed!
    let _live_wal_conn = create_wal_antigravity_conv_db(
        &agy_a.join("conversations").join(format!("{conv_id}.db")),
        conv_id,
        &proj_a_uri,
        "machine-a-orphaned-uuid",
        "live-wal-step-payload",
    );

    // Write annotations.pbtxt, transcript.jsonl (with truncated_fields), transcript_full.jsonl,
    // user artifact + .metadata.json sidecar, and junk files!
    let brain_dir = agy_a.join("brain").join(conv_id);
    let logs_dir = brain_dir.join(".system_generated/logs");
    fs::create_dir_all(&logs_dir).unwrap();
    fs::create_dir_all(agy_a.join("annotations")).unwrap();
    fs::write(
        agy_a.join("annotations").join(format!("{conv_id}.pbtxt")),
        "title:\"Refactor Payment Engine\"\n",
    )
    .unwrap();

    let compact_lines = [
        json!({
            "step_index": 0,
            "source": "USER_EXPLICIT",
            "type": "USER_INPUT",
            "created_at": "2026-12-01T09:58:00.000Z",
            "content": "<USER_REQUEST>\nRefactor payment lock ordering\n</USER_REQUEST>"
        }),
        json!({
            "step_index": 1,
            "source": "MODEL",
            "type": "PLANNER_RESPONSE",
            "created_at": "2026-12-01T09:59:00.000Z",
            "model": "gemini-3-pro",
            "content": "Truncated...",
            "thinking": "Truncated thought...",
            "truncated_fields": ["content", "thinking"],
            "input_tokens": 120,
            "output_tokens": 45,
            "cache_read_tokens": 30,
            "tool_calls": [{ "id": "tc-1", "name": "read_file", "args": { "path": "\"src/pay.rs\"", "limit": "50" } }]
        }),
        json!({
            "step_index": 2,
            "source": "SYSTEM",
            "type": "GENERIC",
            "created_at": "2026-12-01T09:59:10.000Z",
            "content": "noisy tool result"
        }),
        json!({
            "step_index": 3,
            "source": "SYSTEM",
            "type": "ERROR_MESSAGE",
            "created_at": "2026-12-01T09:59:20.000Z",
            "error": "rate limit retry"
        }),
    ];
    let full_lines = [
        compact_lines[0].clone(),
        json!({
            "step_index": 1,
            "source": "MODEL",
            "type": "PLANNER_RESPONSE",
            "created_at": "2026-12-01T09:59:00.000Z",
            "content": "Full hydrated assistant explanation of lock hierarchy.",
            "thinking": "Full hydrated chain-of-thought reasoning."
        }),
        compact_lines[2].clone(),
        compact_lines[3].clone(),
    ];
    fs::write(
        logs_dir.join("transcript.jsonl"),
        compact_lines
            .iter()
            .map(|v| serde_json::to_string(v).unwrap())
            .collect::<Vec<_>>()
            .join("\n")
            + "\n{corrupt-trailing-line",
    )
    .unwrap();
    fs::write(
        logs_dir.join("transcript_full.jsonl"),
        full_lines
            .iter()
            .map(|v| serde_json::to_string(v).unwrap())
            .collect::<Vec<_>>()
            .join("\n")
            + "\n",
    )
    .unwrap();

    // User artifact + sidecar metadata + junk directories/files
    fs::write(brain_dir.join("plan.md"), "# Payment Plan\nLock A before B.\n").unwrap();
    fs::write(
        brain_dir.join("plan.md.metadata.json"),
        r#"{"summary":"Lock ordering migration plan"}"#,
    )
    .unwrap();
    fs::create_dir_all(brain_dir.join("node_modules/pkg")).unwrap();
    fs::write(brain_dir.join("node_modules/pkg/index.js"), "ignored").unwrap();
    fs::create_dir_all(brain_dir.join("task-42")).unwrap();
    fs::write(brain_dir.join("task-42/scratch.md"), "ignored").unwrap();
    fs::write(brain_dir.join(".DS_Store"), "ignored").unwrap();
    fs::write(brain_dir.join("recording.mp4"), "ignored").unwrap();

    let adapter = AntigravityAdapter::new();
    let listed = adapter
        .list_sessions(&ListFilter {
            env: Some(env_a.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].conversation_id, conv_id);
    assert!(listed[0].has_native_store);
    assert!(listed[0].has_transcript);

    // Include subagents -> subagent appears, RC-5 CLI row STILL excluded
    let listed_with_sub = adapter
        .list_sessions(&ListFilter {
            env: Some(env_a.clone()),
            include_subagents: true,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(listed_with_sub.len(), 2);
    assert!(!listed_with_sub
        .iter()
        .any(|s| s.conversation_id == cli_mirrored_id));

    // Export from Machine A (with live WAL still open!)
    let exported = adapter
        .export_session(
            conv_id,
            &ExportOptions {
                env: Some(env_a.clone()),
                include_tool_results: false,
                include_system_messages: false,
                include_native_mirror: true,
                include_full_transcript: false,
                since_step_index: None,
            },
        )
        .await
        .unwrap();

    assert_eq!(exported.title, "Refactor Payment Engine");
    assert_eq!(exported.turns.len(), 3); // USER_INPUT, PLANNER_RESPONSE, ERROR_MESSAGE (GENERIC skipped)
    assert_eq!(exported.turns[0].content, "Refactor payment lock ordering");
    assert_eq!(
        exported.turns[1].content,
        "Full hydrated assistant explanation of lock hierarchy."
    );
    assert_eq!(
        exported.turns[1].thinking.as_deref(),
        Some("Full hydrated chain-of-thought reasoning.")
    );
    assert_eq!(exported.turns[1].tool_calls[0].name, "read_file");
    assert_eq!(
        exported.turns[1].tool_calls[0]
            .arguments
            .as_ref()
            .unwrap()["limit"],
        json!(50)
    );
    assert_eq!(exported.turns[2].role, TurnRole::System);

    // Check triaged artifacts + clean standalone VACUUM INTO `.db` containing uncommitted WAL step 1!
    let art_paths: Vec<&str> = exported
        .artifacts
        .iter()
        .map(|a| a.relative_path.as_str())
        .collect();
    assert!(art_paths.contains(&"plan.md"));
    assert!(art_paths.contains(&ANTIGRAVITY_NATIVE_DB_KEY));
    assert!(art_paths.contains(&ANTIGRAVITY_NATIVE_SUMMARY_KEY));
    assert!(art_paths.contains(&ANTIGRAVITY_NATIVE_RAW_SUMMARY_KEY));
    assert!(art_paths.contains(&ANTIGRAVITY_NATIVE_ANNOTATIONS_KEY));
    assert!(art_paths.contains(&ANTIGRAVITY_NATIVE_TRANSCRIPT_KEY));
    assert!(art_paths.contains(&ANTIGRAVITY_NATIVE_TRANSCRIPT_FULL_KEY)); // small <= 512 KiB
    assert!(!art_paths.iter().any(|p| p.contains("node_modules")));
    assert!(!art_paths.iter().any(|p| p.contains("task-42")));
    assert!(!art_paths.iter().any(|p| p.ends_with(".mp4")));
    assert!(!art_paths.iter().any(|p| p.ends_with(".metadata.json")));

    let plan_art = exported
        .artifacts
        .iter()
        .find(|a| a.relative_path == "plan.md")
        .unwrap();
    assert_eq!(
        plan_art.summary.as_deref(),
        Some("Lock ordering migration plan")
    );

    let db_art = exported
        .artifacts
        .iter()
        .find(|a| a.relative_path == ANTIGRAVITY_NATIVE_DB_KEY)
        .unwrap();
    assert!(is_valid_sqlite_bytes(&db_art.bytes));
    // Verify clean snapshot DB contains the live uncommitted WAL row WITHOUT any -wal sidecar!
    let verify_tmp = TempDir::new().unwrap();
    let verify_db_path = verify_tmp.path().join("clean.db");
    fs::write(&verify_db_path, &db_art.bytes).unwrap();
    let step_cnt: i64 = open_readonly_with_wal_fallback(&verify_db_path, |c| {
        Ok(c.query_row("SELECT count(*) FROM steps", [], |r| r.get(0))?)
    })
    .unwrap();
    assert_eq!(step_cnt, 2, "VACUUM INTO snapshot must include live WAL row 1");

    // Dual-channel Insiders newer-mtime preference
    let insiders_brain = insiders_a.join("brain").join(conv_id);
    fs::create_dir_all(&insiders_brain).unwrap();
    fs::write(
        insiders_brain.join("transcript.jsonl"),
        serde_json::to_string(&json!({
            "step_index": 0,
            "source": "USER_EXPLICIT",
            "type": "USER_INPUT",
            "created_at": "2026-12-02T12:00:00.000Z",
            "content": "<USER_REQUEST>\nInsiders newer turn\n</USER_REQUEST>"
        }))
        .unwrap()
            + "\n",
    )
    .unwrap();
    {
        let ins_sum = Connection::open(insiders_a.join("conversation_summaries.db")).unwrap();
        ins_sum
            .execute_batch(
                "CREATE TABLE conversation_summaries (
                    conversation_id TEXT PRIMARY KEY,
                    title TEXT,
                    step_count INTEGER,
                    last_modified_time DATETIME,
                    workspace_uris TEXT
                );",
            )
            .unwrap();
        ins_sum
            .execute(
                "INSERT INTO conversation_summaries VALUES (?1, 'Insiders Newer', 5, '2026-12-02 12:00:00.000+00:00', ?2)",
                (conv_id, serde_json::to_string(&[&proj_a_uri]).unwrap()),
            )
            .unwrap();
    }
    let exported_insiders = adapter
        .export_session(
            conv_id,
            &ExportOptions {
                env: Some(env_a.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(exported_insiders.title, "Insiders Newer");
    assert_eq!(
        exported_insiders.metadata.as_ref().unwrap()["antigravityChannel"],
        json!("insiders")
    );

    // -----------------------------------------------------------------------
    // Machine B Restore: ProjectId mapping, Sibling retention, Legacy 12-col
    // DB upgrade, Stale WAL cleanup, AND Multi-Head Coexistence!
    // -----------------------------------------------------------------------
    let machine_b = TempDir::new().unwrap();
    let env_b = AdapterEnv::with_home(machine_b.path()).with_macos(true);
    let agy_b = machine_b.path().join(".gemini/antigravity");
    let proj_b = machine_b.path().join("workspace/proj-b");
    fs::create_dir_all(&proj_b).unwrap();
    fs::create_dir_all(&agy_b).unwrap();

    // Register Machine B's project UUID in `~/.gemini/config/projects/machine-b-proj.json`
    let proj_cfg_dir = machine_b.path().join(".gemini/config/projects");
    fs::create_dir_all(&proj_cfg_dir).unwrap();
    fs::write(
        proj_cfg_dir.join("machine-b-proj.json"),
        serde_json::to_string(&json!({
            "id": "machine-b-proj-uuid-9999",
            "projectResources": {
                "resources": [{ "gitFolder": { "folderUri": path_to_file_url(&proj_b) } }]
            }
        }))
        .unwrap(),
    )
    .unwrap();

    assert_eq!(
        resolve_antigravity_machine_project_id(
            &env_b,
            &agy_b,
            Some(&proj_b),
            None,
            "outside-of-project"
        ),
        "machine-b-proj-uuid-9999"
    );

    // Seed an existing sibling conversation in Machine B's agyhub_summaries_proto.pb
    let sibling_summary = encode_proto_fields(&[string_field(1, "Existing Sibling")]).unwrap();
    let initial_proto = upsert_summaries_state_proto(
        None,
        &UpsertSummariesStateEntry {
            conversation_id: "sibling-conv-000",
            raw_summary: &sibling_summary,
            mod_time_unix_sec: Some(1_700_000_000),
            include_mod_time_map: true,
        },
    )
    .unwrap();
    fs::write(agy_b.join(DESKTOP_SUMMARIES_PROTO_FILENAME), &initial_proto).unwrap();

    // Seed a legacy 12-col conversation_summaries.db on Machine B to test safe 21-col migration
    {
        let leg = Connection::open(agy_b.join("conversation_summaries.db")).unwrap();
        leg.execute_batch(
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
                nesting_depth INTEGER
            );",
        )
        .unwrap();
    }

    // Create Head A and Head B snapshots of the SAME conversation!
    let snap_head_a = exported_to_hydrated_snapshot(&exported, "head-a", "pc-1");
    let mut exported_b = exported.clone();
    exported_b.title = "Refactor Payment Engine (Head B)".to_string();
    let snap_head_b = exported_to_hydrated_snapshot(&exported_b, "head-b", "pc-2");

    let head_a_target_id = derive_fork_conversation_uuid(snap_head_a.head.head_id.as_str()).to_string();
    let head_b_target_id = derive_fork_conversation_uuid(snap_head_b.head.head_id.as_str()).to_string();
    assert_ne!(head_a_target_id, head_b_target_id);

    // Restore Head A under `head_a_target_id`
    let res_a = adapter
        .restore_head(
            &snap_head_a,
            &RestoreOptions {
                env: Some(env_b.clone()),
                target_project_path: Some(proj_b.clone()),
                target_conversation_id: Some(head_a_target_id.clone()),
                mode: RestoreMode::Native,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(res_a.mode, RestoreMode::Native);
    assert_eq!(res_a.conversation_id.as_deref(), Some(head_a_target_id.as_str()));
    assert!(res_a.backup_path.is_some());

    // Restore Head B under `head_b_target_id` into the SAME Antigravity instance!
    let res_b = adapter
        .restore_head(
            &snap_head_b,
            &RestoreOptions {
                env: Some(env_b.clone()),
                target_project_path: Some(proj_b.clone()),
                target_conversation_id: Some(head_b_target_id.clone()),
                mode: RestoreMode::Native,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(res_b.conversation_id.as_deref(), Some(head_b_target_id.as_str()));

    // Verify 21-col migration occurred on Machine B's conversation_summaries.db
    let migrated_cols = open_readonly_with_wal_fallback(&agy_b.join("conversation_summaries.db"), |c| {
        Ok(list_sqlite_columns(c, "conversation_summaries"))
    })
    .unwrap();
    assert_eq!(migrated_cols.len(), 21);
    assert!(migrated_cols.contains("app_data_dir"));
    assert!(migrated_cols.contains("raw_summary"));
    assert!(migrated_cols.contains("group_id"));

    // Verify `agyhub_summaries_proto.pb` retains sibling + BOTH Head A and Head B + field 2 + unknown #22/#28!
    let proto_bytes = fs::read(agy_b.join(DESKTOP_SUMMARIES_PROTO_FILENAME)).unwrap();
    let proto_ids = list_summaries_state_conversation_ids(&proto_bytes).unwrap();
    assert!(proto_ids.contains(&"sibling-conv-000".to_string()));
    assert!(proto_ids.contains(&head_a_target_id));
    assert!(proto_ids.contains(&head_b_target_id));
    let top_fields = parse_proto_fields(&proto_bytes).unwrap();
    assert!(
        top_fields.iter().any(|f| f.field_number == 2),
        "Desktop agyhub_summaries_proto.pb MUST contain field 2 modTime map"
    );

    let head_a_raw_summary =
        extract_raw_summary_from_summaries_proto(&proto_bytes, &head_a_target_id).unwrap();
    let head_a_fields = parse_proto_fields(&head_a_raw_summary).unwrap();
    assert_eq!(
        read_string_field(&head_a_fields, 4).as_deref(),
        Some(head_a_target_id.as_str())
    );
    assert_eq!(read_varint_field(&head_a_fields, 5), Some(1)); // normalized to IDLE
    assert_eq!(read_varint_field(&head_a_fields, 22), Some(777)); // preserved unknown #22
    assert_eq!(
        read_string_field(&head_a_fields, 28).as_deref(),
        Some("preserve-unknown-28")
    );

    // Verify staged `.db` for Head A has remapped `trajectory_meta`, remapped workspace URI,
    // Machine B's `projectId`, AND preserved opaque `#15`!
    let head_a_db_path = agy_b
        .join("conversations")
        .join(format!("{head_a_target_id}.db"));
    let (traj_id, meta_blob_a): (String, Vec<u8>) =
        open_readonly_with_wal_fallback(&head_a_db_path, |c| {
            let tid: String =
                c.query_row("SELECT trajectory_id FROM trajectory_meta LIMIT 1", [], |r| {
                    r.get(0)
                })?;
            let blob: Vec<u8> = c.query_row(
                "SELECT data FROM trajectory_metadata_blob WHERE id = 'main'",
                [],
                |r| r.get(0),
            )?;
            Ok((tid, blob))
        })
        .unwrap();
    assert_eq!(traj_id, head_a_target_id);
    let meta_fields = parse_proto_fields(&meta_blob_a).unwrap();
    assert_eq!(
        read_string_field(&meta_fields, 6).as_deref(),
        Some(head_a_target_id.as_str())
    );
    assert_eq!(
        read_string_field(&meta_fields, 18).as_deref(),
        Some("machine-b-proj-uuid-9999")
    );
    assert_eq!(
        read_bytes_field(&meta_fields, 15),
        Some(b"opaque-secret-payload-15".as_slice())
    );

    // Round-trip list & re-export BOTH heads on Machine B!
    let listed_b = adapter
        .list_sessions(&ListFilter {
            env: Some(env_b.clone()),
            project_path: Some(proj_b.to_string_lossy().into_owned()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(listed_b.len(), 2);

    // Diverged WAL collision guard: mutate Head A's DB in WAL mode with row 99, verify restore
    // without `force` fails, then restore with `force` succeeds and removes stale `-wal` so row 99 does NOT replay!
    {
        let mut_conn = Connection::open(&head_a_db_path).unwrap();
        mut_conn
            .execute_batch(
                "PRAGMA journal_mode = WAL;
                 PRAGMA wal_autocheckpoint = 0;
                 INSERT INTO steps (idx, step_type, status, step_payload) VALUES (99, 'STALE', 'DONE', X'CAFE');",
            )
            .unwrap();
        // Verify collision error without `force`
        let err = adapter
            .restore_head(
                &snap_head_a,
                &RestoreOptions {
                    env: Some(env_b.clone()),
                    target_project_path: Some(proj_b.clone()),
                    target_conversation_id: Some(head_a_target_id.clone()),
                    mode: RestoreMode::Native,
                    force: false,
                    ..Default::default()
                },
            )
            .await;
        assert!(err.is_err(), "diverged WAL DB must reject overwrite without force");
    }

    // With `force: true`, restore succeeds and removes stale `-wal` so row 99 is gone!
    adapter
        .restore_head(
            &snap_head_a,
            &RestoreOptions {
                env: Some(env_b.clone()),
                target_project_path: Some(proj_b.clone()),
                target_conversation_id: Some(head_a_target_id.clone()),
                mode: RestoreMode::Native,
                force: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(!agy_b
        .join("conversations")
        .join(format!("{head_a_target_id}.db-wal"))
        .exists());
    let has_row_99: i64 = open_readonly_with_wal_fallback(&head_a_db_path, |c| {
        Ok(c.query_row("SELECT count(*) FROM steps WHERE idx = 99", [], |r| {
            r.get(0)
        })?)
    })
    .unwrap();
    assert_eq!(has_row_99, 0, "stale WAL row 99 must not replay after forced restore");

    // Verify LS process detection ignores CLI and catches Desktop
    let mock_ps = "101 /usr/local/bin/language_server --app_data_dir antigravity-cli\n202 /Applications/Antigravity.app/Contents/Resources/language_server --app_data_dir antigravity\n";
    let (running, pids) =
        detect_running_antigravity_language_server(&env_b, &agy_b, Some(mock_ps));
    assert!(running);
    assert_eq!(pids, vec![202]);

    // Unsafe traversal ID rejection
    assert!(adapter
        .export_session("../escape", &ExportOptions { env: Some(env_b.clone()), ..Default::default() })
        .await
        .is_err());
    assert!(adapter
        .restore_head(
            &snap_head_a,
            &RestoreOptions {
                env: Some(env_b),
                target_conversation_id: Some("../escape".to_string()),
                mode: RestoreMode::Native,
                ..Default::default()
            },
        )
        .await
        .is_err());
}

// ---------------------------------------------------------------------------
// 3. Antigravity CLI (`agy-cli`, #2): Isolation, Cross-Surface, Multi-Head & Security
// ---------------------------------------------------------------------------

#[tokio::test]
async fn agy_cli_isolation_cross_surface_portability_multi_head_and_shell_id_guard() {
    let tmp = TempDir::new().unwrap();
    let custom_cli_home = tmp.path().join("custom-agy-cli");
    let env = AdapterEnv::with_home(tmp.path())
        .with_env("ANTIGRAVITY_CLI_HOME", custom_cli_home.to_string_lossy());
    let proj_a = tmp.path().join("proj-a");
    let proj_b = tmp.path().join("proj-b");
    fs::create_dir_all(&proj_a).unwrap();
    fs::create_dir_all(&proj_b).unwrap();

    // Seed CLI conversation + Desktop-owned row (must skip) + `is_internal: true` row (must skip)
    let cli_conv_id = "agy-cli-conv-1001";
    let desktop_only_id = "desktop-only-2002";
    let internal_id = "internal-helper-3003";

    let _wal_conn = create_wal_antigravity_conv_db(
        &custom_cli_home
            .join("conversations")
            .join(format!("{cli_conv_id}.db")),
        cli_conv_id,
        &path_to_file_url(&proj_a),
        "default-cli-project",
        "cli-wal-step",
    );
    fs::create_dir_all(custom_cli_home.join("cache")).unwrap();
    fs::write(
        custom_cli_home.join("cache/last_conversations.json"),
        serde_json::to_string(&json!({ proj_a.to_string_lossy().as_ref(): cli_conv_id })).unwrap(),
    )
    .unwrap();
    fs::write(
        custom_cli_home.join("cache/conversation_metadata.json"),
        serde_json::to_string(&json!({
            "conversations": {
                internal_id: { "is_internal": true, "last_modified_time": "2026-12-01T12:00:00Z" }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    {
        let sum_db = Connection::open(custom_cli_home.join("conversation_summaries.db")).unwrap();
        sum_db
            .execute_batch(
                "CREATE TABLE conversation_summaries (
                    conversation_id TEXT PRIMARY KEY,
                    title TEXT,
                    step_count INTEGER,
                    last_modified_time DATETIME,
                    workspace_uris TEXT,
                    app_data_dir TEXT
                );",
            )
            .unwrap();
        sum_db
            .execute(
                "INSERT INTO conversation_summaries VALUES (?1, 'Desktop Row', 5, '2026-12-01 12:00:00+00:00', '', 'antigravity')",
                [desktop_only_id],
            )
            .unwrap();
        sum_db
            .execute(
                "INSERT INTO conversation_summaries VALUES (?1, 'Internal Row', 5, '2026-12-01 12:00:00+00:00', '', 'antigravity-cli')",
                [internal_id],
            )
            .unwrap();
    }

    let cli_adapter = AgyCliAdapter::new();
    assert!(cli_adapter.detect(&env).await.unwrap().detected);

    // Native-store-only CLI session (no transcript.jsonl) is still listed, while desktop & internal are filtered
    let listed = cli_adapter
        .list_sessions(&ListFilter {
            env: Some(env.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].conversation_id, cli_conv_id);
    assert!(listed[0].has_native_store);

    let exported_cli = cli_adapter
        .export_session(
            cli_conv_id,
            &ExportOptions {
                env: Some(env.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(exported_cli
        .artifacts
        .iter()
        .any(|a| a.relative_path == AGY_CLI_NATIVE_DB_KEY));

    // Bidirectional cross-surface restore: agy-cli export -> Desktop Antigravity native restore!
    let snap_cli = exported_to_hydrated_snapshot(&exported_cli, "cli-main", "mac-1");
    let desktop_res = AntigravityAdapter::new()
        .restore_head(
            &snap_cli,
            &RestoreOptions {
                env: Some(env.clone()),
                target_project_path: Some(proj_b.clone()),
                mode: RestoreMode::Native,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(desktop_res.mode, RestoreMode::Native);
    assert!(desktop_res.native_path.unwrap().is_file());

    // Multi-head restore into `agy-cli`: Head A & Head B coexist, `jetbox_summaries_proto.pb` has field 1 ONLY!
    let res_a = cli_adapter
        .restore_head(
            &snap_cli,
            &RestoreOptions {
                env: Some(env.clone()),
                target_project_path: Some(proj_b.clone()),
                target_conversation_id: Some("cli-head-a".to_string()),
                mode: RestoreMode::Native,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let res_b = cli_adapter
        .restore_head(
            &snap_cli,
            &RestoreOptions {
                env: Some(env.clone()),
                target_project_path: Some(proj_b.clone()),
                target_conversation_id: Some("cli-head-b".to_string()),
                mode: RestoreMode::Native,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(res_a.launch_command.unwrap().contains("agy --resume cli-head-a"));
    assert!(res_b.launch_command.unwrap().contains("agy --resume cli-head-b"));

    // Verify `jetbox_summaries_proto.pb` has field 1 ONLY (NO field 2!)
    let jetbox_bytes = fs::read(custom_cli_home.join(CLI_SUMMARIES_PROTO_FILENAME)).unwrap();
    let jetbox_fields = parse_proto_fields(&jetbox_bytes).unwrap();
    assert!(
        !jetbox_fields.iter().any(|f| f.field_number == 2),
        "CLI jetbox_summaries_proto.pb MUST NOT emit field 2"
    );
    let jetbox_ids = list_summaries_state_conversation_ids(&jetbox_bytes).unwrap();
    assert!(jetbox_ids.contains(&"cli-head-a".to_string()));
    assert!(jetbox_ids.contains(&"cli-head-b".to_string()));

    // Shell metacharacter / flag-injection IDs MUST be rejected!
    for bad_id in [
        "foo;touch_pwn",
        "$(id)",
        "--dangerously-skip-permissions",
        "../escape",
    ] {
        let err = cli_adapter
            .restore_head(
                &snap_cli,
                &RestoreOptions {
                    env: Some(env.clone()),
                    target_project_path: Some(proj_b.clone()),
                    target_conversation_id: Some(bad_id.to_string()),
                    mode: RestoreMode::Native,
                    ..Default::default()
                },
            )
            .await;
        assert!(err.is_err(), "bad ID '{bad_id}' must be rejected");
    }
}

// ---------------------------------------------------------------------------
// 4. Claude Code (#3): Sidechain, parentUuid, Tool Pairing, Restore & Multi-Head
// ---------------------------------------------------------------------------

#[tokio::test]
async fn claude_code_export_restore_roundtrip_collision_and_multi_head() {
    let tmp = TempDir::new().unwrap();
    let cfg_dir = tmp.path().join("custom-claude");
    let env = AdapterEnv::with_home(tmp.path())
        .with_env("CLAUDE_CONFIG_DIR", cfg_dir.to_string_lossy());
    let proj_a = tmp.path().join("proj-a");
    let proj_b = tmp.path().join("proj-b");
    fs::create_dir_all(&proj_a).unwrap();
    fs::create_dir_all(&proj_b).unwrap();

    let encoded_a = encode_claude_project_path(&env, &proj_a);
    let proj_dir_a = cfg_dir.join("projects").join(&encoded_a);
    fs::create_dir_all(&proj_dir_a).unwrap();

    let main_id = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
    let main_lines = [
        json!({ "type": "summary", "summary": "Optimize SQLite FTS5" }),
        json!({
            "uuid": "u-1",
            "parentUuid": null,
            "sessionId": main_id,
            "isSidechain": false,
            "cwd": proj_a.to_string_lossy(),
            "timestamp": "2026-12-01T10:00:00Z",
            "type": "user",
            "message": { "role": "user", "content": "Why is FTS5 slow?" }
        }),
        json!({
            "uuid": "u-side",
            "parentUuid": "u-1",
            "sessionId": main_id,
            "isSidechain": true,
            "cwd": proj_a.to_string_lossy(),
            "timestamp": "2026-12-01T10:00:02Z",
            "type": "assistant",
            "message": { "role": "assistant", "content": [{ "type": "text", "text": "sidechain hidden" }] }
        }),
        json!({
            "uuid": "a-1",
            "parentUuid": "u-1",
            "sessionId": main_id,
            "isSidechain": false,
            "cwd": proj_a.to_string_lossy(),
            "timestamp": "2026-12-01T10:00:05Z",
            "type": "assistant",
            "message": {
                "role": "assistant",
                "model": "claude-sonnet-4-5",
                "usage": { "input_tokens": 500, "output_tokens": 120, "cache_read_input_tokens": 200 },
                "content": [
                    { "type": "thinking", "thinking": "Check trigram index." },
                    { "type": "tool_use", "id": "tu-1", "name": "grep", "input": { "q": "fts5" } },
                    { "type": "text", "text": "Inspecting FTS5 virtual table definition." }
                ]
            }
        }),
        json!({
            "uuid": "u-tool-only",
            "parentUuid": "a-1",
            "sessionId": main_id,
            "isSidechain": false,
            "cwd": proj_a.to_string_lossy(),
            "timestamp": "2026-12-01T10:00:06Z",
            "type": "user",
            "message": {
                "role": "user",
                "content": [{ "type": "tool_result", "tool_use_id": "tu-1", "content": "CREATE VIRTUAL TABLE fts_turns" }]
            }
        }),
    ];
    write_jsonl_records(&proj_dir_a.join(format!("{main_id}.jsonl")), &main_lines).unwrap();

    // Sidechain file `agent-*.jsonl` (skipped unless include_subagents)
    write_jsonl_records(
        &proj_dir_a.join("agent-sub1.jsonl"),
        &[json!({
            "uuid": "s-1",
            "sessionId": "agent-sub1",
            "cwd": proj_a.to_string_lossy(),
            "timestamp": "2026-12-01T10:00:09Z",
            "type": "user",
            "message": { "role": "user", "content": "subagent prompt" }
        })],
    )
    .unwrap();

    let adapter = ClaudeCodeAdapter::new();
    assert!(adapter.detect(&env).await.unwrap().detected);

    let listed = adapter
        .list_sessions(&ListFilter {
            env: Some(env.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].conversation_id, main_id);
    assert_eq!(listed[0].title, "Optimize SQLite FTS5");

    let exported = adapter
        .export_session(
            main_id,
            &ExportOptions {
                env: Some(env.clone()),
                include_tool_results: false,
                include_system_messages: false,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(exported.turns.len(), 2); // u-1 + a-1 (sidechain & tool_result-only skipped)
    assert_eq!(exported.turns[1].native_parent_turn_id.as_deref(), Some("u-1"));
    assert_eq!(exported.turns[1].thinking.as_deref(), Some("Check trigram index."));
    assert_eq!(
        exported.turns[1].usage.as_ref().unwrap().cache_read_tokens,
        Some(200)
    );
    assert_eq!(
        exported.turns[1].tool_calls[0].output,
        Some(json!("CREATE VIRTUAL TABLE fts_turns"))
    );

    // Native restore onto remapped `proj_b` + multi-head coexistence (Head A & Head B)
    let snap = exported_to_hydrated_snapshot(&exported, "main", "pc-1");
    let head_a = "10000000-0000-4000-8000-00000000000a";
    let head_b = "10000000-0000-4000-8000-00000000000b";

    let res_a = adapter
        .restore_head(
            &snap,
            &RestoreOptions {
                env: Some(env.clone()),
                target_project_path: Some(proj_b.clone()),
                target_conversation_id: Some(head_a.to_string()),
                mode: RestoreMode::Native,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(res_a.launch_command.unwrap().contains(&format!("claude --resume {head_a}")));

    // Collision guard without `force`
    assert!(adapter
        .restore_head(
            &snap,
            &RestoreOptions {
                env: Some(env.clone()),
                target_project_path: Some(proj_b.clone()),
                target_conversation_id: Some(head_a.to_string()),
                mode: RestoreMode::Native,
                force: false,
                ..Default::default()
            },
        )
        .await
        .is_err());

    // Forced overwrite succeeds
    assert!(adapter
        .restore_head(
            &snap,
            &RestoreOptions {
                env: Some(env.clone()),
                target_project_path: Some(proj_b.clone()),
                target_conversation_id: Some(head_a.to_string()),
                mode: RestoreMode::Native,
                force: true,
                ..Default::default()
            },
        )
        .await
        .is_ok());

    // Restore Head B alongside Head A -> both coexist in proj_b!
    adapter
        .restore_head(
            &snap,
            &RestoreOptions {
                env: Some(env.clone()),
                target_project_path: Some(proj_b.clone()),
                target_conversation_id: Some(head_b.to_string()),
                mode: RestoreMode::Native,
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let listed_b = adapter
        .list_sessions(&ListFilter {
            env: Some(env.clone()),
            project_path: Some(proj_b.to_string_lossy().into_owned()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(listed_b.len(), 2);

    // Unsafe traversal ID rejection
    assert!(adapter
        .restore_head(
            &snap,
            &RestoreOptions {
                env: Some(env),
                target_project_path: Some(proj_b),
                target_conversation_id: Some("../pwn".to_string()),
                mode: RestoreMode::Native,
                ..Default::default()
            },
        )
        .await
        .is_err());
}

// ---------------------------------------------------------------------------
// 5. Codex (#4): CODEX_HOME, Dedup, Reasoning, Function Call, Restore & Multi-Head
// ---------------------------------------------------------------------------

#[tokio::test]
async fn codex_export_dedup_restore_collision_and_multi_head() {
    let tmp = TempDir::new().unwrap();
    let codex_home = tmp.path().join("custom-codex");
    let env = AdapterEnv::with_home(tmp.path())
        .with_env("CODEX_HOME", codex_home.to_string_lossy());
    let proj_a = tmp.path().join("proj-a");
    let proj_b = tmp.path().join("proj-b");
    fs::create_dir_all(&proj_a).unwrap();
    fs::create_dir_all(&proj_b).unwrap();

    let conv_id = "22222222-3333-4444-8555-666666666666";
    let rollout_path = codex_home
        .join("sessions/2026/12/01")
        .join(format!("rollout-2026-12-01T10-00-00-{conv_id}.jsonl"));
    write_jsonl_records(
        &rollout_path,
        &[
            json!({
                "timestamp": "2026-12-01T10:00:00Z",
                "type": "session_meta",
                "payload": { "id": conv_id, "cwd": proj_a.to_string_lossy() }
            }),
            json!({
                "timestamp": "2026-12-01T10:00:01Z",
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "user",
                    "content": [{ "type": "input_text", "text": "Build release binary" }]
                }
            }),
            // Duplicate event_msg must NOT duplicate structured response_item turns
            json!({
                "timestamp": "2026-12-01T10:00:01Z",
                "type": "event_msg",
                "payload": { "type": "user_message", "message": "Build release binary" }
            }),
            json!({
                "timestamp": "2026-12-01T10:00:02Z",
                "type": "response_item",
                "payload": {
                    "type": "reasoning",
                    "summary": [{ "type": "summary_text", "text": "Run cargo build --release" }]
                }
            }),
            json!({
                "timestamp": "2026-12-01T10:00:03Z",
                "type": "response_item",
                "payload": {
                    "type": "function_call",
                    "name": "shell",
                    "call_id": "fc-1",
                    "arguments": "{\"cmd\":\"cargo build --release\"}"
                }
            }),
            json!({
                "timestamp": "2026-12-01T10:00:05Z",
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "assistant",
                    "content": [{ "type": "output_text", "text": "Build succeeded." }]
                }
            }),
        ],
    )
    .unwrap();

    let adapter = CodexAdapter::new();
    assert!(adapter.detect(&env).await.unwrap().detected);

    let exported = adapter
        .export_session(
            conv_id,
            &ExportOptions {
                env: Some(env.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(exported.turns.len(), 3); // user, function_call (with thinking!), assistant message
    assert_eq!(exported.turns[1].turn_type, TurnType::ToolCall);
    assert_eq!(
        exported.turns[1].thinking.as_deref(),
        Some("Run cargo build --release")
    );
    assert_eq!(
        exported.turns[1].tool_calls[0].arguments.as_ref().unwrap()["cmd"],
        json!("cargo build --release")
    );

    // Multi-head native restore onto proj_b
    let snap = exported_to_hydrated_snapshot(&exported, "codex-main", "pc-1");
    let head_a = "20000000-0000-4000-8000-00000000000a";
    let head_b = "20000000-0000-4000-8000-00000000000b";

    let res_a = adapter
        .restore_head(
            &snap,
            &RestoreOptions {
                env: Some(env.clone()),
                target_project_path: Some(proj_b.clone()),
                target_conversation_id: Some(head_a.to_string()),
                mode: RestoreMode::Native,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(res_a.launch_command.unwrap().contains(&format!("codex resume {head_a}")));

    // Collision guard without force
    assert!(adapter
        .restore_head(
            &snap,
            &RestoreOptions {
                env: Some(env.clone()),
                target_project_path: Some(proj_b.clone()),
                target_conversation_id: Some(head_a.to_string()),
                mode: RestoreMode::Native,
                force: false,
                ..Default::default()
            },
        )
        .await
        .is_err());

    // Restore Head B -> coexists cleanly with Head A
    adapter
        .restore_head(
            &snap,
            &RestoreOptions {
                env: Some(env.clone()),
                target_project_path: Some(proj_b.clone()),
                target_conversation_id: Some(head_b.to_string()),
                mode: RestoreMode::Native,
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let listed_b = adapter
        .list_sessions(&ListFilter {
            env: Some(env),
            project_path: Some(proj_b.to_string_lossy().into_owned()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(listed_b.len(), 2);
}

// ---------------------------------------------------------------------------
// 6. Gemini CLI (#5): JSON + JSONL $set + Corrupt Line Tolerance + Multi-Head
// ---------------------------------------------------------------------------

#[tokio::test]
async fn gemini_cli_json_jsonl_resilience_native_restore_and_multi_head() {
    let tmp = TempDir::new().unwrap();
    let gemini_cli_home = tmp.path().join("gem-home");
    let env = AdapterEnv::with_home(tmp.path())
        .with_env("GEMINI_CLI_HOME", gemini_cli_home.to_string_lossy());
    let proj_a = tmp.path().join("proj-a");
    let proj_b = tmp.path().join("proj-b");
    fs::create_dir_all(&proj_a).unwrap();
    fs::create_dir_all(&proj_b).unwrap();

    let proj_tmp = gemini_cli_home.join(".gemini/tmp/hash-proj-a");
    let chats_dir = proj_tmp.join("chats");
    fs::create_dir_all(&chats_dir).unwrap();
    fs::write(proj_tmp.join(".project_root"), proj_a.to_string_lossy().as_bytes()).unwrap();

    // 1. `.json` snapshot with thoughts + toolCalls + functionResponse + tokens
    fs::write(
        chats_dir.join("session-2026-12-01T10-00-gem-json-1.json"),
        serde_json::to_string_pretty(&json!({
            "sessionId": "gem-json-1",
            "startTime": "2026-12-01T10:00:00Z",
            "lastUpdated": "2026-12-01T10:01:00Z",
            "summary": "Audit OAuth flow",
            "messages": [
                { "type": "user", "content": "Check PKCE verifier", "timestamp": "2026-12-01T10:00:00Z" },
                {
                    "type": "gemini",
                    "model": "gemini-2.5-pro",
                    "timestamp": "2026-12-01T10:00:30Z",
                    "thoughts": [{ "subject": "PKCE", "description": "Verify S256 challenge" }],
                    "content": "PKCE verifier uses S256 properly.",
                    "toolCalls": [{
                        "id": "call-1",
                        "name": "read_file",
                        "args": { "path": "auth.rs" },
                        "result": [{ "functionResponse": { "response": { "output": "fn verify_pkce() {}" } } }]
                    }],
                    "tokens": { "input": 100, "output": 40, "cached": 25 }
                }
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    // 2. `.jsonl` append log with `$set` summary patch + literal `null`, `42`, `[]`, malformed lines!
    fs::write(
        chats_dir.join("session-gem-jsonl-2.jsonl"),
        [
            "null",
            "42",
            "[]",
            "{broken-json",
            &serde_json::to_string(&json!({
                "type": "session",
                "sessionId": "gem-jsonl-2",
                "startTime": "2026-12-01T11:00:00Z"
            }))
            .unwrap(),
            &serde_json::to_string(&json!({
                "type": "user",
                "content": "Explain JSONL patch",
                "timestamp": "2026-12-01T11:00:05Z"
            }))
            .unwrap(),
            &serde_json::to_string(&json!({
                "$set": { "summary": "Patched JSONL Title", "lastUpdated": "2026-12-01T11:05:00Z" }
            }))
            .unwrap(),
        ]
        .join("\n")
            + "\n",
    )
    .unwrap();

    let adapter = GeminiCliAdapter::new();
    assert!(adapter.detect(&env).await.unwrap().detected);

    let listed = adapter
        .list_sessions(&ListFilter {
            env: Some(env.clone()),
            project_path: Some(proj_a.to_string_lossy().into_owned()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(listed.len(), 2);

    let exp_json = adapter
        .export_session(
            "gem-json-1",
            &ExportOptions {
                env: Some(env.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(exp_json.title, "Audit OAuth flow");
    assert_eq!(
        exp_json.turns[1].thinking.as_deref(),
        Some("PKCE: Verify S256 challenge")
    );
    assert_eq!(
        exp_json.turns[1].tool_calls[0].output,
        Some(json!("fn verify_pkce() {}"))
    );
    assert_eq!(
        exp_json.turns[1].usage.as_ref().unwrap().cache_read_tokens,
        Some(25)
    );

    let exp_jsonl = adapter
        .export_session(
            "gem-jsonl-2",
            &ExportOptions {
                env: Some(env.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(exp_jsonl.title, "Patched JSONL Title");
    assert_eq!(exp_jsonl.turns.len(), 1);

    // Native restore onto remapped `proj_b` + collision guard + multi-head coexistence!
    let snap = exported_to_hydrated_snapshot(&exp_json, "gem-main", "pc-1");
    let head_a = "gem-head-a";
    let head_b = "gem-head-b";

    let res_a = adapter
        .restore_head(
            &snap,
            &RestoreOptions {
                env: Some(env.clone()),
                target_project_path: Some(proj_b.clone()),
                target_conversation_id: Some(head_a.to_string()),
                mode: RestoreMode::Native,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(res_a.mode, RestoreMode::Native);
    assert!(res_a.native_path.unwrap().is_file());

    // Collision guard without force
    assert!(adapter
        .restore_head(
            &snap,
            &RestoreOptions {
                env: Some(env.clone()),
                target_project_path: Some(proj_b.clone()),
                target_conversation_id: Some(head_a.to_string()),
                mode: RestoreMode::Native,
                force: false,
                ..Default::default()
            },
        )
        .await
        .is_err());

    // Head B coexists alongside Head A
    adapter
        .restore_head(
            &snap,
            &RestoreOptions {
                env: Some(env.clone()),
                target_project_path: Some(proj_b.clone()),
                target_conversation_id: Some(head_b.to_string()),
                mode: RestoreMode::Native,
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let listed_b = adapter
        .list_sessions(&ListFilter {
            env: Some(env.clone()),
            project_path: Some(proj_b.to_string_lossy().into_owned()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(listed_b.len(), 2);

    // Handoff mode still produces `gemini -i "Read ..."`
    let handoff_res = adapter
        .restore_head(
            &snap,
            &RestoreOptions {
                env: Some(env),
                target_project_path: Some(proj_b),
                mode: RestoreMode::Handoff,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(handoff_res.mode, RestoreMode::Handoff);
    assert!(handoff_res.launch_command.unwrap().contains("gemini -i"));
}

// ---------------------------------------------------------------------------
// 7. Generic Declarative Drivers (SqliteSessionDriver + JsonlSessionDriver)
// ---------------------------------------------------------------------------

#[test]
fn generic_sqlite_and_jsonl_drivers_handle_wal_corrupt_dbs_and_mtime_skip() {
    let tmp = TempDir::new().unwrap();
    let env = AdapterEnv::with_home(tmp.path());

    // 1. Corrupt SQLite DB -> SqliteSessionDriver returns empty cleanly without panicking
    let corrupt_db = tmp.path().join("corrupt.sqlite");
    fs::write(&corrupt_db, b"not a valid sqlite file at all").unwrap();
    let sql_driver = SqliteSessionDriver::new(SqliteDriverConfig::standard(
        HarnessId::Opencode,
        "OpenCode",
    ));
    assert!(sql_driver
        .list_sessions(&corrupt_db, &env, &ListFilter::default())
        .is_empty());

    // 2. Live WAL SQLite DB -> SqliteSessionDriver lists & exports cleanly
    let live_db = tmp.path().join("live.sqlite");
    let conn = Connection::open(&live_db).unwrap();
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA wal_autocheckpoint = 0;
         CREATE TABLE sessions (id TEXT PRIMARY KEY, title TEXT, cwd TEXT, updated_at INTEGER);
         CREATE TABLE messages (id INTEGER PRIMARY KEY, session_id TEXT, role TEXT, content TEXT, created_at INTEGER);
         INSERT INTO sessions VALUES ('s-1', 'Generic SQLite Test', '/tmp/proj', 1764560000);
         INSERT INTO messages VALUES (1, 's-1', 'user', 'Hello SQLite', 1764560000);
         INSERT INTO messages VALUES (2, 's-1', 'assistant', 'Hi from WAL', 1764560005);",
    )
    .unwrap();

    let bytes = snapshot_sqlite_db_bytes(&live_db).unwrap();
    assert!(is_valid_sqlite_bytes(&bytes));

    let summaries = sql_driver.list_sessions(&live_db, &env, &ListFilter::default());
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].title, "Generic SQLite Test");
    let exported = sql_driver
        .export_session(&live_db, "s-1", &ExportOptions::default())
        .unwrap();
    assert_eq!(exported.turns.len(), 2);
    assert_eq!(exported.turns[1].content, "Hi from WAL");

    // 3. JsonlSessionDriver discovery, parsing, and mtime fast-skip
    let jsonl_dir = tmp.path().join("jsonl-sessions");
    fs::create_dir_all(&jsonl_dir).unwrap();
    write_jsonl_records(
        &jsonl_dir.join("j-1.jsonl"),
        &[
            json!({ "sessionId": "j-1", "cwd": "/tmp/proj", "role": "user", "content": "Hello JSONL", "timestamp": "2026-12-01T10:00:00Z" }),
            json!({ "role": "assistant", "content": "World JSONL", "timestamp": "2026-12-01T10:00:05Z" }),
        ],
    )
    .unwrap();

    let jsonl_driver = JsonlSessionDriver::new(JsonlDriverConfig::standard(
        HarnessId::Cursor,
        "Cursor",
    ));
    let j_list = jsonl_driver.list_sessions(&jsonl_dir, &env, &ListFilter::default());
    assert_eq!(j_list.len(), 1);
    assert_eq!(j_list[0].conversation_id, "j-1");

    // Future modified_after_ms skips unchanged file!
    let skipped = jsonl_driver.list_sessions(
        &jsonl_dir,
        &env,
        &ListFilter {
            modified_after_ms: Some(i64::MAX / 2),
            ..Default::default()
        },
    );
    assert!(skipped.is_empty());
}

#[tokio::test]
async fn antigravity_legacy_pb_and_bloated_transcript_triage_and_cross_harness_to_agy_cli() {
    let tmp = TempDir::new().unwrap();
    let env = AdapterEnv::with_home(tmp.path());
    let agy_dir = tmp.path().join(".gemini/antigravity");
    let proj_dir = tmp.path().join("code/demo");
    fs::create_dir_all(&proj_dir).unwrap();

    // Legacy `.pb` conversation + >512 KiB bloated `transcript_full.jsonl`
    let pb_conv_id = "legacy-pb-conv-777";
    fs::create_dir_all(agy_dir.join("conversations")).unwrap();
    fs::write(
        agy_dir.join("conversations").join(format!("{pb_conv_id}.pb")),
        b"LEGACY-PB-BINARY-PAYLOAD-V1",
    )
    .unwrap();
    let logs_dir = agy_dir
        .join("brain")
        .join(pb_conv_id)
        .join(".system_generated/logs");
    fs::create_dir_all(&logs_dir).unwrap();
    fs::write(
        logs_dir.join("transcript.jsonl"),
        serde_json::to_string(&json!({
            "step_index": 0,
            "source": "USER_EXPLICIT",
            "type": "USER_INPUT",
            "created_at": "2026-12-01T10:00:00Z",
            "content": "<USER_REQUEST>\nLegacy pb request\n</USER_REQUEST>"
        }))
        .unwrap()
            + "\n",
    )
    .unwrap();
    let bloated_full = format!(
        "{{\"step_index\":0,\"type\":\"USER_INPUT\",\"content\":\"{}\"}}\n",
        "X".repeat(600 * 1024)
    );
    fs::write(logs_dir.join("transcript_full.jsonl"), &bloated_full).unwrap();

    let agy_adapter = AntigravityAdapter::new();
    // Default export skips bloated transcript_full.jsonl (> 512 KiB)
    let exp_default = agy_adapter
        .export_session(
            pb_conv_id,
            &ExportOptions {
                env: Some(env.clone()),
                include_full_transcript: false,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(!exp_default
        .artifacts
        .iter()
        .any(|a| a.relative_path == ANTIGRAVITY_NATIVE_TRANSCRIPT_FULL_KEY));

    // Opt-in `include_full_transcript: true` keeps it
    let exp_full = agy_adapter
        .export_session(
            pb_conv_id,
            &ExportOptions {
                env: Some(env.clone()),
                include_full_transcript: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(exp_full
        .artifacts
        .iter()
        .any(|a| a.relative_path == ANTIGRAVITY_NATIVE_TRANSCRIPT_FULL_KEY));

    // Restore `.pb` into a second machine + verify idempotent repeat restore without `force`!
    let dest_tmp = TempDir::new().unwrap();
    let env_dest = AdapterEnv::with_home(dest_tmp.path());
    let snap_pb = exported_to_hydrated_snapshot(&exp_default, "pb-main", "pc-1");
    let r1 = agy_adapter
        .restore_head(
            &snap_pb,
            &RestoreOptions {
                env: Some(env_dest.clone()),
                target_project_path: Some(proj_dir.clone()),
                mode: RestoreMode::Native,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(r1.native_path.unwrap().ends_with("legacy-pb-conv-777.pb"));
    // Identical content -> idempotent success even with `force: false`
    agy_adapter
        .restore_head(
            &snap_pb,
            &RestoreOptions {
                env: Some(env_dest.clone()),
                target_project_path: Some(proj_dir.clone()),
                mode: RestoreMode::Native,
                force: false,
                ..Default::default()
            },
        )
        .await
        .unwrap();

    // Cross-harness synthesis: restore a Claude-origin snapshot (no .db/.pb) into `agy-cli`
    let mut claude_exported = exp_default.clone();
    claude_exported.harness = HarnessId::ClaudeCode;
    claude_exported.conversation_id = "unsafe;shell$id".to_string(); // must be sanitized to safe UUID!
    claude_exported.artifacts.clear();
    let claude_snap = exported_to_hydrated_snapshot(&claude_exported, "cross", "pc-1");

    let cli_res = AgyCliAdapter::new()
        .restore_head(
            &claude_snap,
            &RestoreOptions {
                env: Some(env_dest.clone()),
                target_project_path: Some(proj_dir),
                mode: RestoreMode::Auto,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let synthesized_id = cli_res.conversation_id.unwrap();
    assert!(!synthesized_id.contains(';'));
    assert!(cli_res.native_path.unwrap().ends_with("transcript.jsonl"));
    // Round-trip export synthesized `agy-cli` conversation!
    let re_exported = AgyCliAdapter::new()
        .export_session(
            &synthesized_id,
            &ExportOptions {
                env: Some(env_dest),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(re_exported.turns.len(), 1);
    assert_eq!(re_exported.turns[0].content, "Legacy pb request");
}

#[tokio::test]
async fn codex_legacy_meta_and_event_msg_fallback_plus_unsafe_id_guards() {
    let tmp = TempDir::new().unwrap();
    let env = AdapterEnv::with_home(tmp.path());
    let codex_dir = tmp.path().join(".codex/sessions/2026/12/01");
    fs::create_dir_all(&codex_dir).unwrap();

    write_jsonl_records(
        &codex_dir.join("rollout-legacy.jsonl"),
        &[
            json!({ "id": "legacy-codex-42", "cwd": "/tmp/legacy-proj" }),
            json!({
                "timestamp": "2026-12-01T10:00:00Z",
                "type": "event_msg",
                "payload": { "type": "user_message", "message": "Event-only prompt" }
            }),
            json!({
                "timestamp": "2026-12-01T10:00:02Z",
                "type": "event_msg",
                "payload": { "type": "agent_response", "message": "Event-only reply" }
            }),
        ],
    )
    .unwrap();

    let codex = CodexAdapter::new();
    let exported = codex
        .export_session(
            "legacy-codex-42",
            &ExportOptions {
                env: Some(env.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(exported.project_path.as_deref(), Some("/tmp/legacy-proj"));
    assert_eq!(exported.turns.len(), 2);
    assert_eq!(exported.turns[0].content, "Event-only prompt");
    assert_eq!(exported.turns[1].content, "Event-only reply");

    // Unsafe target_conversation_id rejected by both Codex and Gemini CLI
    let snap = exported_to_hydrated_snapshot(&exported, "bad", "pc-1");
    assert!(codex
        .restore_head(
            &snap,
            &RestoreOptions {
                env: Some(env.clone()),
                target_conversation_id: Some("../escape".to_string()),
                mode: RestoreMode::Native,
                ..Default::default()
            },
        )
        .await
        .is_err());
    assert!(GeminiCliAdapter::new()
        .restore_head(
            &snap,
            &RestoreOptions {
                env: Some(env),
                target_conversation_id: Some("bad;id".to_string()),
                mode: RestoreMode::Native,
                ..Default::default()
            },
        )
        .await
        .is_err());
}

#[tokio::test]
async fn group_a_adapters_and_handoff_block_tcc_protected_paths_with_zero_syscalls() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path();
    let env_mac = AdapterEnv::with_home(home).with_macos(true);

    // Seed an existing session under ~/Documents/... to prove detect/list/export skip/block
    // TCC-protected paths WITHOUT probing or reading them, and leave another TCC path
    // non-existent to prove restore/handoff NEVER creates directories inside TCC folders.
    let docs_agy = home.join("Documents/tcc-antigravity");
    let docs_agy_cli = home.join("Documents/tcc-agy-cli");
    let docs_claude = home.join("Documents/tcc-claude");
    let docs_codex = home.join("Documents/tcc-codex");
    let docs_gemini_home = home.join("Documents/tcc-gemini-home");
    let docs_handoff_out = home.join("Desktop/tcc-handoff-bundle");
    let downloads_handoff_out = home.join("Downloads/tcc-handoff-2");
    let icloud_handoff_out = home.join("Library/Mobile Documents/tcc-handoff-3");

    // Pre-create data in `docs_agy` and `docs_agy_cli` to prove TCC guard blocks BEFORE reading!
    fs::create_dir_all(docs_agy.join("brain/conv-tcc-1")).unwrap();
    fs::write(
        docs_agy.join("brain/conv-tcc-1/transcript.jsonl"),
        r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"secret"}"#,
    )
    .unwrap();
    fs::create_dir_all(docs_agy_cli.join("brain/conv-tcc-2")).unwrap();
    fs::write(
        docs_agy_cli.join("brain/conv-tcc-2/transcript.jsonl"),
        r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"secret"}"#,
    )
    .unwrap();

    // Build a realistic snapshot with an Antigravity native mirror so Auto mode also exercises
    // native restore paths on Antigravity & AgyCli.
    let exported = ExportedSession {
        harness: HarnessId::Antigravity,
        conversation_id: "11111111-2222-4333-8444-555555555555".to_string(),
        title: "TCC Guard Test".to_string(),
        project_path: Some(home.join("code/safe-proj").to_string_lossy().into_owned()),
        workspace_paths: vec![home.join("code/safe-proj").to_string_lossy().into_owned()],
        code_commit_sha: None,
        code_branch: None,
        tags: vec!["test".to_string()],
        created_at: "2026-12-01T10:00:00.000Z".to_string(),
        updated_at: "2026-12-01T10:05:00.000Z".to_string(),
        turns: vec![huma_adapters::ExportedTurn {
            step_index: Some(1),
            role: TurnRole::User,
            turn_type: TurnType::Message,
            content: "Check TCC guards".to_string(),
            thinking: None,
            tool_calls: Vec::new(),
            model: None,
            status: huma_core::model::TurnStatus::Completed,
            usage: None,
            code_provenance: None,
            created_at: "2026-12-01T10:00:00.000Z".to_string(),
            native_turn_id: None,
            native_parent_turn_id: None,
            metadata: None,
        }],
        artifacts: vec![huma_adapters::ExportedArtifact {
            relative_path: ANTIGRAVITY_NATIVE_PB_KEY.to_string(),
            artifact_kind: ArtifactKind::NativeMirror,
            bytes: b"dummy-pb-payload".to_vec(),
            mime_type: Some("application/octet-stream".to_string()),
            summary: None,
        }],
        context_markdown: Some("# Context\n".to_string()),
        metadata: None,
    };
    let snap = exported_to_hydrated_snapshot(&exported, "tcc-branch", "pc-mac");

    // 1. Antigravity (#1): detect/list skip TCC; export & native/auto restore return TccProtectedPath
    let agy_tcc = AntigravityAdapter::with_dirs(docs_agy.clone(), None);
    assert!(!agy_tcc.detect(&env_mac).await.unwrap().detected);
    assert!(agy_tcc
        .list_sessions(&ListFilter {
            env: Some(env_mac.clone()),
            ..Default::default()
        })
        .await
        .unwrap()
        .is_empty());

    let agy_exp_err = agy_tcc
        .export_session(
            "conv-tcc-1",
            &ExportOptions {
                env: Some(env_mac.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(
        matches!(agy_exp_err, AdapterError::TccProtectedPath { .. }),
        "expected TccProtectedPath for antigravity export, got: {agy_exp_err:?}"
    );

    let agy_restore_dir = home.join("Documents/tcc-antigravity-restore-target");
    let agy_restore_adapter = AntigravityAdapter::with_dirs(agy_restore_dir.clone(), None);
    for mode in [RestoreMode::Native, RestoreMode::Auto] {
        let err = agy_restore_adapter
            .restore_head(
                &snap,
                &RestoreOptions {
                    env: Some(env_mac.clone()),
                    mode,
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(
            matches!(err, AdapterError::TccProtectedPath { .. }),
            "expected TccProtectedPath for antigravity restore ({mode:?}), got: {err:?}"
        );
    }
    assert!(
        !agy_restore_dir.exists(),
        "antigravity restore must NOT create TCC-protected dir"
    );

    // Dual-channel TCC guard: stable under ~/Documents is skipped while safe insiders succeeds
    let safe_insiders = home.join("safe-antigravity-insiders");
    fs::create_dir_all(safe_insiders.join("brain/conv-tcc-1")).unwrap();
    fs::write(
        safe_insiders.join("brain/conv-tcc-1/transcript.jsonl"),
        r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"safe insiders prompt"}"#,
    )
    .unwrap();
    let agy_mixed = AntigravityAdapter::with_dirs(docs_agy.clone(), Some(safe_insiders.clone()));
    assert_eq!(
        agy_mixed.resolve_conversation_base_dir(&env_mac, "conv-tcc-1"),
        safe_insiders
    );
    let safe_exp = agy_mixed
        .export_session(
            "conv-tcc-1",
            &ExportOptions {
                env: Some(env_mac.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(safe_exp.turns[0].content, "safe insiders prompt");

    // Machine projectId lookup returns fallback without probing TCC-protected config dirs
    assert_eq!(
        resolve_antigravity_machine_project_id(
            &env_mac,
            &docs_agy,
            Some(&home.join("code/safe-proj")),
            None,
            "outside-of-project",
        ),
        "outside-of-project"
    );

    // 2. AgyCli (#2): env var override into ~/Documents -> detect/list skip; export & restore error
    let env_agy_cli_tcc = env_mac
        .clone()
        .with_env("ANTIGRAVITY_CLI_HOME", docs_agy_cli.to_string_lossy());
    let agy_cli = AgyCliAdapter::new();
    assert!(!agy_cli.detect(&env_agy_cli_tcc).await.unwrap().detected);
    assert!(agy_cli
        .list_sessions(&ListFilter {
            env: Some(env_agy_cli_tcc.clone()),
            ..Default::default()
        })
        .await
        .unwrap()
        .is_empty());
    let agy_cli_exp_err = agy_cli
        .export_session(
            "conv-tcc-2",
            &ExportOptions {
                env: Some(env_agy_cli_tcc.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(
        agy_cli_exp_err,
        AdapterError::TccProtectedPath { .. }
    ));

    let agy_cli_restore_dir = home.join("Documents/tcc-agy-cli-restore-target");
    let env_agy_cli_restore = env_mac
        .clone()
        .with_env("ANTIGRAVITY_CLI_HOME", agy_cli_restore_dir.to_string_lossy());
    for mode in [RestoreMode::Native, RestoreMode::Auto] {
        let err = agy_cli
            .restore_head(
                &snap,
                &RestoreOptions {
                    env: Some(env_agy_cli_restore.clone()),
                    mode,
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(err, AdapterError::TccProtectedPath { .. }));
    }
    assert!(!agy_cli_restore_dir.exists());

    // 3. ClaudeCode (#3): CLAUDE_CONFIG_DIR under ~/Documents -> export & restore return TccProtectedPath
    let env_claude_tcc = env_mac
        .clone()
        .with_env("CLAUDE_CONFIG_DIR", docs_claude.to_string_lossy());
    let claude = ClaudeCodeAdapter::new();
    assert!(!claude.detect(&env_claude_tcc).await.unwrap().detected);
    assert!(claude
        .list_sessions(&ListFilter {
            env: Some(env_claude_tcc.clone()),
            ..Default::default()
        })
        .await
        .unwrap()
        .is_empty());
    assert!(matches!(
        claude
            .export_session(
                "any-session",
                &ExportOptions {
                    env: Some(env_claude_tcc.clone()),
                    ..Default::default()
                }
            )
            .await
            .unwrap_err(),
        AdapterError::TccProtectedPath { .. }
    ));
    assert!(matches!(
        claude
            .restore_head(
                &snap,
                &RestoreOptions {
                    env: Some(env_claude_tcc.clone()),
                    mode: RestoreMode::Native,
                    ..Default::default()
                }
            )
            .await
            .unwrap_err(),
        AdapterError::TccProtectedPath { .. }
    ));
    assert!(!docs_claude.exists());

    // 4. Codex (#4): CODEX_HOME under ~/Documents -> export & restore return TccProtectedPath
    let env_codex_tcc = env_mac
        .clone()
        .with_env("CODEX_HOME", docs_codex.to_string_lossy());
    let codex = CodexAdapter::new();
    assert!(!codex.detect(&env_codex_tcc).await.unwrap().detected);
    assert!(codex
        .list_sessions(&ListFilter {
            env: Some(env_codex_tcc.clone()),
            ..Default::default()
        })
        .await
        .unwrap()
        .is_empty());
    assert!(matches!(
        codex
            .export_session(
                "any-session",
                &ExportOptions {
                    env: Some(env_codex_tcc.clone()),
                    ..Default::default()
                }
            )
            .await
            .unwrap_err(),
        AdapterError::TccProtectedPath { .. }
    ));
    assert!(matches!(
        codex
            .restore_head(
                &snap,
                &RestoreOptions {
                    env: Some(env_codex_tcc.clone()),
                    mode: RestoreMode::Native,
                    ..Default::default()
                }
            )
            .await
            .unwrap_err(),
        AdapterError::TccProtectedPath { .. }
    ));
    assert!(!docs_codex.exists());

    // 5. GeminiCli (#5): GEMINI_CLI_HOME under ~/Documents -> export & restore return TccProtectedPath
    let env_gemini_tcc = env_mac
        .clone()
        .with_env("GEMINI_CLI_HOME", docs_gemini_home.to_string_lossy());
    let gemini = GeminiCliAdapter::new();
    assert!(!gemini.detect(&env_gemini_tcc).await.unwrap().detected);
    assert!(gemini
        .list_sessions(&ListFilter {
            env: Some(env_gemini_tcc.clone()),
            ..Default::default()
        })
        .await
        .unwrap()
        .is_empty());
    assert!(matches!(
        gemini
            .export_session(
                "any-session",
                &ExportOptions {
                    env: Some(env_gemini_tcc.clone()),
                    ..Default::default()
                }
            )
            .await
            .unwrap_err(),
        AdapterError::TccProtectedPath { .. }
    ));
    assert!(matches!(
        gemini
            .restore_head(
                &snap,
                &RestoreOptions {
                    env: Some(env_gemini_tcc.clone()),
                    mode: RestoreMode::Native,
                    ..Default::default()
                }
            )
            .await
            .unwrap_err(),
        AdapterError::TccProtectedPath { .. }
    ));
    assert!(!docs_gemini_home.exists());

    // 6. Handoff (`materialize_handoff_bundle` & `create_handoff_restore`): Desktop, Downloads,
    //    iCloud Mobile Documents, and APFS `/System/Volumes/Data/...` all return TccProtectedPath!
    for tcc_out in [&docs_handoff_out, &downloads_handoff_out, &icloud_handoff_out] {
        let err = materialize_handoff_bundle(&env_mac, &snap, Some(tcc_out)).unwrap_err();
        assert!(
            matches!(err, AdapterError::TccProtectedPath { .. }),
            "expected TccProtectedPath for handoff out_dir {}, got: {err:?}",
            tcc_out.display()
        );
        assert!(
            !tcc_out.exists(),
            "materialize_handoff_bundle must NOT create {}",
            tcc_out.display()
        );
    }

    let handoff_restore_err = create_handoff_restore(
        HarnessId::ClaudeCode,
        "Claude Code",
        &snap,
        &RestoreOptions {
            env: Some(env_mac.clone()),
            out_dir: Some(docs_handoff_out.clone()),
            mode: RestoreMode::Handoff,
            ..Default::default()
        },
        None::<fn(&Path, &Path) -> String>,
        Some("claude"),
    )
    .unwrap_err();
    assert!(matches!(
        handoff_restore_err,
        AdapterError::TccProtectedPath { .. }
    ));
    assert!(!docs_handoff_out.exists());

    // Adapter Handoff mode with TCC out_dir also returns TccProtectedPath
    let claude_handoff_err = claude
        .restore_head(
            &snap,
            &RestoreOptions {
                env: Some(env_mac.clone()),
                out_dir: Some(docs_handoff_out.clone()),
                mode: RestoreMode::Handoff,
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(
        claude_handoff_err,
        AdapterError::TccProtectedPath { .. }
    ));

    // 7. Generic JSONL & SQLite drivers also enforce TCC guards on list/export
    let jsonl_driver = JsonlSessionDriver::new(JsonlDriverConfig::standard(
        HarnessId::Manual,
        "Manual",
    ));
    let tcc_jsonl_dir = home.join("Documents/tcc-jsonl");
    assert!(jsonl_driver
        .list_sessions(&tcc_jsonl_dir, &env_mac, &ListFilter::default())
        .is_empty());
    assert!(matches!(
        jsonl_driver
            .export_session(
                &tcc_jsonl_dir,
                "s1",
                &ExportOptions {
                    env: Some(env_mac.clone()),
                    ..Default::default()
                }
            )
            .unwrap_err(),
        AdapterError::TccProtectedPath { .. }
    ));

    let sqlite_driver = SqliteSessionDriver::new(SqliteDriverConfig::standard(
        HarnessId::Manual,
        "Manual",
    ));
    let tcc_sqlite_db = home.join("Documents/tcc-driver.db");
    assert!(sqlite_driver
        .list_sessions(&tcc_sqlite_db, &env_mac, &ListFilter::default())
        .is_empty());
    assert!(matches!(
        sqlite_driver
            .export_session(
                &tcc_sqlite_db,
                "s1",
                &ExportOptions {
                    env: Some(env_mac),
                    ..Default::default()
                }
            )
            .unwrap_err(),
        AdapterError::TccProtectedPath { .. }
    ));
}
