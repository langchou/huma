//! Golden regression, security, multi-head coexistence, and registry test suite for
//! Tier 1 Group B Flagship Adapters (#6–#10) + full 10-adapter Tier 1 Registry:
//! - `opencode` (#6)
//! - `cursor` (#7)
//! - `pi` (#8 — including single-file multi-head native tree restore!)
//! - `pi-desktop` (#9)
//! - `kimi` (#10)
//! - `AdapterRegistry::with_tier1` (all 10 unique Tier 1 adapters)

use huma_adapters::generic::utils::{md5_hex, path_to_file_url};
use huma_adapters::tier1::kimi::{encode_kimi_work_dir_hash, sanitize_kimi_session_id};
use huma_adapters::tier1::pi::{
    encode_pi_project_path, list_pi_tree_leaf_ids, parse_pi_session_file_at_leaf,
};
use huma_adapters::tier1::{
    tier1_adapters, CursorAdapter, KimiAdapter, OpenCodeAdapter, PiAdapter, PiDesktopAdapter,
};
use huma_adapters::{
    AdapterEnv, AdapterRegistry, ExportOptions, ExportedSession, HarnessAdapter,
    HydratedBranchHead, HydratedHeadSnapshot, ListFilter, RestoreMode, RestoreOptions,
};
use huma_core::hlc::Hlc;
use huma_core::ids::{
    derive_fork_conversation_uuid, ContentHash, HarnessId, HeadId, OrgId, ProjectId, SessionId,
};
use huma_core::model::{
    ForkReason, HeadForkOrigin, HeadStatus, Session, SessionHead, SessionVisibility, SnapshotKind,
    SnapshotObject, TokenUsage, ToolCall, TurnObject, TurnRole, TurnStatus, TurnType,
};
use rusqlite::Connection;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use tempfile::TempDir;

// ---------------------------------------------------------------------------
// Shared Test Helpers
// ---------------------------------------------------------------------------

fn hash_str(s: &str) -> ContentHash {
    let digest = Sha256::digest(s.as_bytes());
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&digest);
    ContentHash::from_bytes(arr)
}

#[allow(clippy::too_many_arguments)]
fn make_turn(
    session_id: SessionId,
    harness: HarnessId,
    device_id: &str,
    seq: u64,
    role: TurnRole,
    content: &str,
    created_at: &str,
    parent: Option<&ContentHash>,
    model: Option<&str>,
    thinking: Option<&str>,
    tool_calls: Vec<ToolCall>,
    usage: Option<TokenUsage>,
) -> TurnObject {
    let key = format!(
        "{session_id}:{seq}:{}:{content}:{}",
        role.as_str(),
        parent.map(|p| p.as_str()).unwrap_or("root")
    );
    let hlc = Hlc {
        physical_ms: 1_764_600_000_000 + seq * 1000,
        logical: 1,
        node_id: [0x22; 8],
    };
    TurnObject {
        turn_hash: hash_str(&key),
        session_id,
        parent_turn_ids: parent.into_iter().cloned().collect(),
        seq_hint: seq,
        step_index: Some(seq),
        role,
        turn_type: if content.starts_with("[Tool call") && !tool_calls.is_empty() {
            TurnType::ToolCall
        } else {
            TurnType::Message
        },
        source_harness: harness,
        source_device: device_id.to_string(),
        model: model.map(ToString::to_string),
        status: TurnStatus::Completed,
        code_provenance: None,
        usage,
        content: content.to_string(),
        thinking: thinking.map(ToString::to_string),
        tool_calls,
        pack_hash: None,
        dlp_redactions: 0,
        created_at: created_at.to_string(),
        hlc,
        metadata: None,
    }
}

fn exported_to_hydrated_snapshot(
    exported: &ExportedSession,
    head_branch: &str,
    device_id: &str,
) -> HydratedHeadSnapshot {
    let hlc = Hlc {
        physical_ms: 1_764_600_000_000,
        logical: 1,
        node_id: [0x33; 8],
    };
    let project_id = ProjectId::new("dir-0123456789abcdef").unwrap();
    let session_id = SessionId::deterministic_v7(
        1_764_600_000_000,
        &project_id,
        exported.harness,
        &exported.conversation_id,
    );
    let head_id = HeadId::new(device_id, exported.harness, head_branch);

    let mut turns = Vec::new();
    let mut prev_hash: Option<ContentHash> = None;
    for (idx, t) in exported.turns.iter().enumerate() {
        let th = hash_str(&format!("{}:{idx}:{}", exported.conversation_id, t.content));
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

    let snapshot_hash = hash_str(&format!(
        "snap:{}:{}:{}",
        exported.conversation_id,
        head_branch,
        turns.len()
    ));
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
        artifact_count: 0,
        has_native_mirror: false,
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
        artifacts: Vec::new(),
        context_markdown: exported.context_markdown.clone(),
        extra_heads: Vec::new(),
    }
}

fn make_fake_executable(dir: &Path, name: &str) {
    fs::create_dir_all(dir).unwrap();
    let bin = dir.join(name);
    fs::write(&bin, "#!/bin/sh\nexit 0\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&bin).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&bin, perms).unwrap();
    }
}

// ===========================================================================
// 1. OpenCode (#6): SQLite v1 + v2 (WAL) + Legacy JSON + Traversal & Null Security
//    + Subagent Filter + Native Restore + Multi-Head Coexistence + Handoff
// ===========================================================================

#[tokio::test]
async fn opencode_v1_v2_legacy_security_and_native_coexistence_restore() {
    let home = TempDir::new().unwrap();
    let xdg_data = TempDir::new().unwrap();
    let proj_a = TempDir::new().unwrap();
    let proj_b = TempDir::new().unwrap();
    let proj_a_str = proj_a.path().to_string_lossy().into_owned();

    let oc_data = xdg_data.path().join("opencode");
    fs::create_dir_all(&oc_data).unwrap();

    // Seed WAL-mode opencode.db with BOTH v1 (session/message/part + subagent) AND v2 (session_v2/session_message)
    let db_path = oc_data.join("opencode.db");
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE session (id TEXT PRIMARY KEY, directory TEXT, title TEXT, parent_id TEXT, time_created INTEGER, time_updated INTEGER);
             CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, data TEXT);
             CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT, time_created INTEGER, data TEXT);
             CREATE TABLE session_v2 (id TEXT PRIMARY KEY, directory TEXT, title TEXT, parent_id TEXT, created_at INTEGER, updated_at INTEGER);
             CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT, role TEXT, content TEXT, model TEXT, created_at INTEGER);",
        )
        .unwrap();

        // v1 parent session with reasoning + tool call + step-finish tokens
        conn.execute(
            "INSERT INTO session VALUES (?1, ?2, ?3, NULL, ?4, ?5)",
            rusqlite::params![
                "oc-v1",
                &proj_a_str,
                "OpenCode V1 Session",
                1_764_600_000_000_i64,
                1_764_600_010_000_i64
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message VALUES ('m1', 'oc-v1', 1764600001000, ?1)",
            [json!({ "role": "user", "time": { "created": 1_764_600_001_000_i64 } }).to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part VALUES ('p1', 'm1', 'oc-v1', 1764600001000, ?1)",
            [json!({ "type": "text", "text": "Fix Rust borrow checker error" }).to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message VALUES ('m2', 'oc-v1', 1764600005000, ?1)",
            [json!({ "role": "assistant", "providerID": "anthropic", "modelID": "claude-sonnet-4" }).to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part VALUES ('p2a', 'm2', 'oc-v1', 1764600005001, ?1)",
            [json!({ "type": "reasoning", "text": "Split mutable borrow into two scopes." }).to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part VALUES ('p2b', 'm2', 'oc-v1', 1764600005002, ?1)",
            [json!({
                "type": "tool",
                "tool": "cargo_check",
                "callID": "call_oc_1",
                "state": { "status": "completed", "input": { "pkg": "huma-adapters" }, "output": "Finished dev profile" }
            })
            .to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part VALUES ('p2c', 'm2', 'oc-v1', 1764600005003, ?1)",
            [json!({ "type": "text", "text": "Resolved the borrow issue cleanly." }).to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part VALUES ('p2d', 'm2', 'oc-v1', 1764600005004, ?1)",
            [json!({ "type": "step-finish", "tokens": { "input": 320, "output": 95, "cache": { "read": 80 } } }).to_string()],
        )
        .unwrap();

        // v1 child subagent session (parent_id != NULL -> hidden unless include_subagents)
        conn.execute(
            "INSERT INTO session VALUES ('oc-sub', ?1, 'Subagent Task', 'oc-v1', 1764600002000, 1764600003000)",
            [&proj_a_str],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message VALUES ('sm1', 'oc-sub', 1764600002500, ?1)",
            [json!({ "role": "user" }).to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part VALUES ('sp1', 'sm1', 'oc-sub', 1764600002500, ?1)",
            [json!({ "type": "text", "text": "Inspect sub-module" }).to_string()],
        )
        .unwrap();

        // v2 session
        conn.execute(
            "INSERT INTO session_v2 VALUES ('oc-v2', ?1, 'OpenCode V2 Session', NULL, 1764600020000, 1764600030000)",
            [&proj_a_str],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_message VALUES ('vm1', 'oc-v2', 'user', 'Upgrade schema v2', NULL, 1764600021000)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_message VALUES ('vm2', 'oc-v2', 'assistant', 'Upgraded to v2.', 'gpt-5', 1764600025000)",
            [],
        )
        .unwrap();
    }

    // Seed legacy JSON storage + traversal attack + literal `null` JSON files
    let outside_secret_dir = home.path().join("outside-secret");
    fs::create_dir_all(&outside_secret_dir).unwrap();
    fs::write(
        outside_secret_dir.join("leak.json"),
        json!({ "type": "text", "text": "TOP_SECRET_OUTSIDE_STORAGE" }).to_string(),
    )
    .unwrap();

    let storage_dir = oc_data.join("storage");
    let sess_dir = storage_dir.join("session").join("p0");
    let safe_msg_dir = storage_dir.join("message").join("oc-leg");
    let safe_part_dir = storage_dir.join("part").join("lm1");
    fs::create_dir_all(&sess_dir).unwrap();
    fs::create_dir_all(&safe_msg_dir).unwrap();
    fs::create_dir_all(&safe_part_dir).unwrap();

    // Poisoned session ID attempting ../ traversal + literal null session JSON
    fs::write(sess_dir.join("null-sess.json"), "null").unwrap();
    fs::write(
        sess_dir.join("evil-sess.json"),
        json!({
            "id": "../../../../outside-secret",
            "directory": &proj_a_str,
            "title": "Traversal Attack",
            "time": { "created": 1_764_500_000_000_i64 }
        })
        .to_string(),
    )
    .unwrap();

    // Safe legacy session with an evil message ID attempting ../ traversal + null part JSON
    fs::write(
        sess_dir.join("oc-leg.json"),
        json!({
            "id": "oc-leg",
            "directory": &proj_a_str,
            "title": "OpenCode Legacy",
            "time": { "created": 1_764_500_000_000_i64, "updated": 1_764_500_010_000_i64 }
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        safe_msg_dir.join("evil-msg.json"),
        json!({ "id": "../../../../outside-secret", "role": "user", "time": { "created": 1_764_500_000_500_i64 } }).to_string(),
    )
    .unwrap();
    fs::write(
        safe_msg_dir.join("lm1.json"),
        json!({ "id": "lm1", "sessionID": "oc-leg", "role": "user", "time": { "created": 1_764_500_001_000_i64 } }).to_string(),
    )
    .unwrap();
    fs::write(safe_part_dir.join("p-null.json"), "null").unwrap();
    fs::write(
        safe_part_dir.join("lp1.json"),
        json!({ "id": "lp1", "messageID": "lm1", "type": "text", "text": "Legacy JSON prompt" }).to_string(),
    )
    .unwrap();

    let env = AdapterEnv::with_home(home.path())
        .with_env("XDG_DATA_HOME", xdg_data.path().to_string_lossy().into_owned());
    let adapter = OpenCodeAdapter::new();

    // Detection
    let det = adapter.detect(&env).await.unwrap();
    assert!(det.detected);
    assert_eq!(det.harness, HarnessId::Opencode);

    // Listing without subagents: oc-v1, oc-v2, oc-leg (evil traversal & oc-sub excluded)
    let listed = adapter
        .list_sessions(&ListFilter {
            env: Some(env.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    let ids: BTreeSet<String> = listed.iter().map(|s| s.conversation_id.clone()).collect();
    assert_eq!(
        ids,
        BTreeSet::from([
            "oc-leg".to_string(),
            "oc-v1".to_string(),
            "oc-v2".to_string()
        ])
    );

    // Listing WITH subagents includes oc-sub
    let listed_with_sub = adapter
        .list_sessions(&ListFilter {
            env: Some(env.clone()),
            include_subagents: true,
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(listed_with_sub.iter().any(|s| s.conversation_id == "oc-sub"));

    // Security check on legacy session: no secret leakage
    let exp_leg = adapter
        .export_session(
            "oc-leg",
            &ExportOptions {
                env: Some(env.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let leg_all: String = exp_leg.turns.iter().map(|t| t.content.as_str()).collect();
    assert!(leg_all.contains("Legacy JSON prompt"));
    assert!(!leg_all.contains("TOP_SECRET_OUTSIDE_STORAGE"));

    // Export v1 + verify thinking, model, tool call/output, usage
    let exp_v1 = adapter
        .export_session(
            "oc-v1",
            &ExportOptions {
                env: Some(env.clone()),
                include_tool_results: false,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(exp_v1.title, "OpenCode V1 Session");
    assert_eq!(exp_v1.turns.len(), 2);
    assert_eq!(exp_v1.turns[1].model.as_deref(), Some("anthropic/claude-sonnet-4"));
    assert_eq!(
        exp_v1.turns[1].thinking.as_deref(),
        Some("Split mutable borrow into two scopes.")
    );
    assert_eq!(exp_v1.turns[1].tool_calls[0].name, "cargo_check");
    assert_eq!(
        exp_v1.turns[1].tool_calls[0].output,
        Some(Value::String("Finished dev profile".to_string()))
    );
    assert_eq!(exp_v1.turns[1].usage.as_ref().unwrap().input_tokens, Some(320));
    assert_eq!(
        exp_v1.turns[1].usage.as_ref().unwrap().cache_read_tokens,
        Some(80)
    );

    // Export v2
    let exp_v2 = adapter
        .export_session(
            "oc-v2",
            &ExportOptions {
                env: Some(env.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(exp_v2.turns.len(), 2);
    assert_eq!(exp_v2.turns[1].model.as_deref(), Some("gpt-5"));

    // Native restore + multi-head coexistence onto fresh Machine B XDG dir
    let dest_home = TempDir::new().unwrap();
    let dest_xdg = TempDir::new().unwrap();
    let dest_env = AdapterEnv::with_home(dest_home.path())
        .with_env("XDG_DATA_HOME", dest_xdg.path().to_string_lossy().into_owned());

    let snap_a = exported_to_hydrated_snapshot(&exp_v1, "main", "pc-1");
    let snap_b = exported_to_hydrated_snapshot(&exp_v2, "fork", "pc-2");

    let res_a = adapter
        .restore_head(
            &snap_a,
            &RestoreOptions {
                env: Some(dest_env.clone()),
                target_project_path: Some(proj_b.path().to_path_buf()),
                target_conversation_id: Some("oc-head-a".to_string()),
                mode: RestoreMode::Native,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(res_a.mode, RestoreMode::Native);
    assert_eq!(res_a.conversation_id.as_deref(), Some("oc-head-a"));

    // Collision guard rejects duplicate without force
    let dup_err = adapter
        .restore_head(
            &snap_a,
            &RestoreOptions {
                env: Some(dest_env.clone()),
                target_project_path: Some(proj_b.path().to_path_buf()),
                target_conversation_id: Some("oc-head-a".to_string()),
                mode: RestoreMode::Native,
                force: false,
                ..Default::default()
            },
        )
        .await;
    assert!(dup_err.is_err());

    // Sibling Head B coexists cleanly under distinct target_conversation_id
    let res_b = adapter
        .restore_head(
            &snap_b,
            &RestoreOptions {
                env: Some(dest_env.clone()),
                target_project_path: Some(proj_b.path().to_path_buf()),
                target_conversation_id: Some("oc-head-b".to_string()),
                mode: RestoreMode::Native,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(res_b.conversation_id.as_deref(), Some("oc-head-b"));
    assert!(res_b.backup_path.is_some());

    // Round-trip re-export BOTH heads on Machine B
    let rt_a = adapter
        .export_session(
            "oc-head-a",
            &ExportOptions {
                env: Some(dest_env.clone()),
                include_tool_results: false,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(rt_a.turns.len(), 2);
    assert_eq!(rt_a.turns[1].model.as_deref(), Some("anthropic/claude-sonnet-4"));
    assert_eq!(rt_a.turns[1].tool_calls[0].name, "cargo_check");

    let rt_b = adapter
        .export_session(
            "oc-head-b",
            &ExportOptions {
                env: Some(dest_env.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(rt_b.turns.len(), 2);
    assert_eq!(rt_b.turns[0].content, "Upgrade schema v2");

    // Handoff mode
    let handoff = adapter
        .restore_head(
            &snap_a,
            &RestoreOptions {
                env: Some(dest_env.clone()),
                target_project_path: Some(proj_b.path().to_path_buf()),
                mode: RestoreMode::Handoff,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(handoff.mode, RestoreMode::Handoff);
    assert!(handoff.handoff_path.unwrap().is_file());

    // Corrupt SQLite DB returns empty gracefully without crashing
    let corrupt_xdg = TempDir::new().unwrap();
    fs::create_dir_all(corrupt_xdg.path().join("opencode")).unwrap();
    fs::write(corrupt_xdg.path().join("opencode").join("opencode.db"), b"not sqlite").unwrap();
    let corrupt_env = AdapterEnv::with_home(dest_home.path())
        .with_env("XDG_DATA_HOME", corrupt_xdg.path().to_string_lossy().into_owned());
    let empty_list = adapter
        .list_sessions(&ListFilter {
            env: Some(corrupt_env),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(empty_list.is_empty());
}

// ===========================================================================
// 2. Cursor (#7): Workspace/Global state.vscdb + CLI store.db (hex meta + BLOB)
//    + Editor agent-transcripts JSONL + Hermetic Detect + Native & Handoff Restore
// ===========================================================================

#[tokio::test]
async fn cursor_vscdb_workspace_cli_editor_detect_and_roundtrip_restore() {
    let home = TempDir::new().unwrap();
    let proj_a = TempDir::new().unwrap();
    let proj_b = TempDir::new().unwrap();
    let proj_a_str = proj_a.path().to_string_lossy().into_owned();

    // 1. Cursor Desktop workspaceStorage + globalStorage `state.vscdb`
    let cursor_user = home
        .path()
        .join("Library")
        .join("Application Support")
        .join("Cursor")
        .join("User");
    let ws_dir = cursor_user.join("workspaceStorage").join("ws-hash-001");
    let global_dir = cursor_user.join("globalStorage");
    fs::create_dir_all(&ws_dir).unwrap();
    fs::create_dir_all(&global_dir).unwrap();

    // workspace.json maps folder URI -> proj_a
    fs::write(
        ws_dir.join("workspace.json"),
        json!({ "folder": path_to_file_url(proj_a.path()) }).to_string(),
    )
    .unwrap();

    // Workspace state.vscdb has composerData headers pointing to bubbles in globalStorage!
    {
        let conn = Connection::open(ws_dir.join("state.vscdb")).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE ItemTable (key TEXT PRIMARY KEY, value BLOB);",
        )
        .unwrap();
        let composer_data = json!({
            "allComposers": [{
                "composerId": "cur-ws-1",
                "name": "Cursor Workspace Composer",
                "createdAt": 1_764_610_000_000_i64,
                "lastUpdatedAt": 1_764_610_020_000_i64,
                "fullConversationHeadersOnly": [
                    { "bubbleId": "bub-1", "type": 1 },
                    { "bubbleId": "bub-2", "type": 2 }
                ]
            }]
        });
        conn.execute(
            "INSERT INTO ItemTable VALUES ('composer.composerData', ?1)",
            [composer_data.to_string()],
        )
        .unwrap();
    }

    // Global state.vscdb stores the full cursorDiskKV bubble payloads
    {
        let conn = Connection::open(global_dir.join("state.vscdb")).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE cursorDiskKV (key TEXT PRIMARY KEY, value BLOB);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO cursorDiskKV VALUES ('bubbleId:cur-ws-1:bub-1', ?1)",
            [json!({
                "bubbleId": "bub-1",
                "type": 1,
                "text": "Add rate limiting middleware",
                "createdAt": 1_764_610_001_000_i64
            })
            .to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO cursorDiskKV VALUES ('bubbleId:cur-ws-1:bub-2', ?1)",
            [json!({
                "bubbleId": "bub-2",
                "type": 2,
                "text": "Added token bucket rate limiter.",
                "thinking": { "text": "Use sliding window counters per tenant." },
                "modelInfo": { "modelName": "claude-4-sonnet" },
                "tokenCount": { "inputTokens": 410, "outputTokens": 120 },
                "toolFormerData": {
                    "name": "edit_file",
                    "toolCallId": "tc-ws-1",
                    "rawArgs": "{\"path\":\"src/rate_limit.rs\"}",
                    "result": "Updated 42 lines",
                    "status": "completed"
                },
                "createdAt": 1_764_610_015_000_i64
            })
            .to_string()],
        )
        .unwrap();
    }

    // 2. Cursor CLI store.db with hex-encoded meta.value + BLOB blobs.data
    let cli_dir = home.path().join(".cursor").join("chats").join("deadbeef").join("cur-cli-1");
    fs::create_dir_all(&cli_dir).unwrap();
    {
        let conn = Connection::open(cli_dir.join("store.db")).unwrap();
        conn.execute_batch(
            "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT);
             CREATE TABLE blobs (id TEXT PRIMARY KEY, data BLOB);",
        )
        .unwrap();
        let hex_meta = hex::encode(
            json!({
                "agentId": "cur-cli-1",
                "name": "Cursor CLI Chat",
                "cwd": &proj_a_str,
                "createdAt": 1_764_600_000_000_i64
            })
            .to_string()
            .as_bytes(),
        );
        conn.execute("INSERT INTO meta VALUES ('0', ?1)", [hex_meta]).unwrap();
        conn.execute(
            "INSERT INTO blobs VALUES ('b1', ?1)",
            [json!({ "role": "user", "content": "Run unit tests" }).to_string().into_bytes()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO blobs VALUES ('b2', ?1)",
            [json!({ "role": "assistant", "content": "All tests pass." }).to_string().into_bytes()],
        )
        .unwrap();
    }

    // 3. Cursor Editor agent-transcripts JSONL (including `transcript.jsonl` parent-dir session ID)
    let ed_dir = home
        .path()
        .join(".cursor")
        .join("projects")
        .join("my-app")
        .join("agent-transcripts")
        .join("cur-ed-1");
    fs::create_dir_all(&ed_dir).unwrap();
    fs::write(
        ed_dir.join("transcript.jsonl"),
        format!(
            "{}\n{}\n",
            json!({ "role": "user", "cwd": &proj_a_str, "message": { "content": [{ "type": "text", "text": "Refactor navbar" }] } }),
            json!({ "role": "assistant", "message": { "content": [{ "type": "text", "text": "Refactored navbar." }] } }),
        ),
    )
    .unwrap();

    let env = AdapterEnv::with_home(home.path()).with_macos(true);
    let adapter = CursorAdapter::new();

    assert!(adapter.detect(&env).await.unwrap().detected);

    let listed = adapter
        .list_sessions(&ListFilter {
            env: Some(env.clone()),
            project_path: Some(proj_a_str.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    let listed_ids: BTreeSet<String> = listed.iter().map(|s| s.conversation_id.clone()).collect();
    assert_eq!(
        listed_ids,
        BTreeSet::from([
            "cur-cli-1".to_string(),
            "cur-ed-1".to_string(),
            "cur-ws-1".to_string()
        ])
    );

    // Export workspace composer session & verify workspace CWD + global bubble parsing
    let exp_ws = adapter
        .export_session(
            "cur-ws-1",
            &ExportOptions {
                env: Some(env.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(exp_ws.title, "Cursor Workspace Composer");
    assert_eq!(exp_ws.turns.len(), 2);
    assert_eq!(exp_ws.turns[1].model.as_deref(), Some("claude-4-sonnet"));
    assert_eq!(
        exp_ws.turns[1].thinking.as_deref(),
        Some("Use sliding window counters per tenant.")
    );
    assert_eq!(exp_ws.turns[1].tool_calls[0].name, "edit_file");
    assert_eq!(exp_ws.turns[1].usage.as_ref().unwrap().input_tokens, Some(410));

    // Native restore + multi-head coexistence + round-trip re-export on clean home
    let dest_home = TempDir::new().unwrap();
    let dest_env = AdapterEnv::with_home(dest_home.path()).with_macos(true);
    let snap = exported_to_hydrated_snapshot(&exp_ws, "main", "pc-1");

    let res_1 = adapter
        .restore_head(
            &snap,
            &RestoreOptions {
                env: Some(dest_env.clone()),
                target_project_path: Some(proj_b.path().to_path_buf()),
                target_conversation_id: Some("cur-restored-head-1".to_string()),
                mode: RestoreMode::Native,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(res_1.mode, RestoreMode::Native);
    assert!(res_1.native_path.unwrap().is_file());

    let res_2 = adapter
        .restore_head(
            &snap,
            &RestoreOptions {
                env: Some(dest_env.clone()),
                target_project_path: Some(proj_b.path().to_path_buf()),
                target_conversation_id: Some("cur-restored-head-2".to_string()),
                mode: RestoreMode::Native,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(res_2.conversation_id.as_deref(), Some("cur-restored-head-2"));

    let rt = adapter
        .export_session(
            "cur-restored-head-1",
            &ExportOptions {
                env: Some(dest_env.clone()),
                include_tool_results: false,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(rt.title, "Cursor Workspace Composer");
    assert_eq!(rt.turns.len(), 2);
    assert_eq!(rt.turns[1].tool_calls[0].name, "edit_file");
    assert_eq!(
        rt.turns[1].tool_calls[0].output,
        Some(Value::String("Updated 42 lines".to_string()))
    );

    // Hermetic Cursor.app and cursor-agent binary detection on empty home
    let empty_home = TempDir::new().unwrap();
    let empty_env = AdapterEnv::with_home(empty_home.path()).with_macos(true);
    assert!(!adapter.detect(&empty_env).await.unwrap().detected);

    let fake_apps = TempDir::new().unwrap();
    fs::create_dir_all(fake_apps.path().join("Cursor.app")).unwrap();
    let app_env = empty_env
        .clone()
        .with_applications_dirs(vec![fake_apps.path().to_path_buf()]);
    assert!(adapter.detect(&app_env).await.unwrap().detected);

    let fake_bin = TempDir::new().unwrap();
    make_fake_executable(fake_bin.path(), "cursor-agent");
    let bin_env = empty_env.with_env("PATH", fake_bin.path().to_string_lossy().into_owned());
    assert!(adapter.detect(&bin_env).await.unwrap().detected);
}

// ===========================================================================
// 3. Pi Coding Agent (#8): Tree JSONL + Abandoned Fork Exclusion +
//    SPECIAL PHASE 1 MULTI-HEAD SINGLE-FILE NATIVE TREE RESTORE!
// ===========================================================================

#[tokio::test]
async fn pi_tree_parsing_env_override_and_single_file_multi_head_tree_restore() {
    let home = TempDir::new().unwrap();
    let custom_agent_dir = TempDir::new().unwrap();
    let proj_a = TempDir::new().unwrap();
    let proj_b = TempDir::new().unwrap();
    let proj_a_str = proj_a.path().to_string_lossy().into_owned();

    let env = AdapterEnv::with_home(home.path()).with_env(
        "PI_CODING_AGENT_DIR",
        custom_agent_dir.path().to_string_lossy().into_owned(),
    );

    // Seed a v3 Pi tree with an abandoned fork (`dead0001`), `session_info`, `model_change`,
    // `thinking`, `toolCall` + `toolResult`, and `cacheRead`
    let encoded_a = encode_pi_project_path(&env, proj_a.path());
    let sess_dir = custom_agent_dir.path().join("sessions").join(&encoded_a);
    fs::create_dir_all(&sess_dir).unwrap();
    let pi_uuid = "11111111-2222-4333-8444-555555555555";
    let pi_file = sess_dir.join(format!("2026-12-01T10-00-00-000Z_{pi_uuid}.jsonl"));
    let lines = [
        json!({ "type": "session", "version": 3, "id": pi_uuid, "timestamp": "2026-12-01T10:00:00.000Z", "cwd": &proj_a_str }),
        json!({ "type": "session_info", "id": "n0", "parentId": Value::Null, "timestamp": "2026-12-01T10:00:01.000Z", "name": "Design Auth Flow" }),
        json!({ "type": "model_change", "id": "n1", "parentId": "n0", "timestamp": "2026-12-01T10:00:02.000Z", "provider": "anthropic", "modelId": "claude-sonnet-4-5" }),
        json!({ "type": "message", "id": "n2", "parentId": "n1", "timestamp": "2026-12-01T10:00:03.000Z", "message": { "role": "user", "content": [{ "type": "text", "text": "Build auth module" }], "timestamp": 1_764_583_203_000_i64 } }),
        // Abandoned branch off n2 — MUST NOT appear on active branch
        json!({ "type": "message", "id": "dead0001", "parentId": "n2", "timestamp": "2026-12-01T10:00:04.000Z", "message": { "role": "assistant", "content": [{ "type": "text", "text": "ABANDONED_FORK_REPLY" }], "timestamp": 1_764_583_204_000_i64 } }),
        // Active branch off n2 with thinking + toolCall + toolResult
        json!({ "type": "message", "id": "n3", "parentId": "n2", "timestamp": "2026-12-01T10:00:05.000Z", "message": {
            "role": "assistant",
            "provider": "anthropic",
            "model": "claude-sonnet-4-5",
            "content": [
                { "type": "thinking", "thinking": "Check existing middleware first." },
                { "type": "text", "text": "Inspecting auth files." },
                { "type": "toolCall", "id": "call_pi_1", "name": "read_file", "arguments": { "path": "src/auth.rs" } }
            ],
            "usage": { "input": 500, "output": 150, "cacheRead": 200, "totalTokens": 650 },
            "stopReason": "stop",
            "timestamp": 1_764_583_205_000_i64
        }}),
        json!({ "type": "message", "id": "n4", "parentId": "n3", "timestamp": "2026-12-01T10:00:06.000Z", "message": {
            "role": "toolResult",
            "toolCallId": "call_pi_1",
            "toolName": "read_file",
            "content": [{ "type": "text", "text": "pub fn verify_token() {}" }],
            "isError": false,
            "timestamp": 1_764_583_206_000_i64
        }}),
    ];
    fs::write(
        &pi_file,
        format!("{}\n", lines.iter().map(|v| v.to_string()).collect::<Vec<_>>().join("\n")),
    )
    .unwrap();

    let adapter = PiAdapter::new();
    assert!(adapter.detect(&env).await.unwrap().detected);

    let exported = adapter
        .export_session(
            pi_uuid,
            &ExportOptions {
                env: Some(env.clone()),
                include_tool_results: false,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(exported.title, "Design Auth Flow");
    assert_eq!(exported.turns.len(), 2);
    assert!(exported
        .turns
        .iter()
        .all(|t| !t.content.contains("ABANDONED_FORK_REPLY")));
    assert_eq!(
        exported.turns[1].model.as_deref(),
        Some("anthropic/claude-sonnet-4-5")
    );
    assert_eq!(
        exported.turns[1].thinking.as_deref(),
        Some("Check existing middleware first.")
    );
    assert_eq!(
        exported.turns[1].tool_calls[0].output,
        Some(Value::String("pub fn verify_token() {}".to_string()))
    );
    assert_eq!(exported.turns[1].usage.as_ref().unwrap().cache_read_tokens, Some(200));

    // -----------------------------------------------------------------------
    // PHASE 1 FLAGSHIP TEST: Multi-Head Single-File Native Tree Restore!
    // Build ONE Huma Session with:
    //   Shared trunk: T1 (user) -> T2 (assistant)
    //   Primary Head (pc-1:pi:main):   [T1, T2, P3 (user: JWT), P4 (assistant: Added JWT)]
    //   Sibling Head (pc-2:pi:fork1):  [T1, T2, S3 (user: Sessions), S4 (assistant: Added Sessions)]
    // Restore BOTH heads into ONE Pi `.jsonl` file and verify BOTH leaves!
    // -----------------------------------------------------------------------
    let dest_home = TempDir::new().unwrap();
    let dest_env = AdapterEnv::with_home(dest_home.path());
    let hlc = Hlc {
        physical_ms: 1_764_620_000_000,
        logical: 1,
        node_id: [0x44; 8],
    };
    let project_id = ProjectId::new("dir-abcdef0123456789").unwrap();
    let session_id = SessionId::deterministic_v7(
        1_764_620_000_000,
        &project_id,
        HarnessId::Pi,
        "multi-head-origin",
    );

    let t1 = make_turn(
        session_id,
        HarnessId::Pi,
        "pc-1",
        1,
        TurnRole::User,
        "Shared root prompt: design authentication",
        "2026-12-02T10:00:00.000Z",
        None,
        None,
        None,
        Vec::new(),
        None,
    );
    let t2 = make_turn(
        session_id,
        HarnessId::Pi,
        "pc-1",
        2,
        TurnRole::Assistant,
        "Shared plan: compare JWT vs cookie sessions.",
        "2026-12-02T10:00:05.000Z",
        Some(&t1.turn_hash),
        Some("anthropic/claude-sonnet-4-5"),
        None,
        Vec::new(),
        None,
    );
    // Primary head divergent turns
    let p3 = make_turn(
        session_id,
        HarnessId::Pi,
        "pc-1",
        3,
        TurnRole::User,
        "Primary Head: implement stateless JWT",
        "2026-12-02T10:01:00.000Z",
        Some(&t2.turn_hash),
        None,
        None,
        Vec::new(),
        None,
    );
    let p4 = make_turn(
        session_id,
        HarnessId::Pi,
        "pc-1",
        4,
        TurnRole::Assistant,
        "Implemented RS256 JWT tokens.",
        "2026-12-02T10:01:10.000Z",
        Some(&p3.turn_hash),
        Some("anthropic/claude-sonnet-4-5"),
        None,
        Vec::new(),
        None,
    );
    // Sibling head divergent turns branching off T2!
    let s3 = make_turn(
        session_id,
        HarnessId::Pi,
        "pc-2",
        3,
        TurnRole::User,
        "Sibling Head: implement Redis cookie sessions",
        "2026-12-02T10:02:00.000Z",
        Some(&t2.turn_hash),
        None,
        None,
        Vec::new(),
        None,
    );
    let s4 = make_turn(
        session_id,
        HarnessId::Pi,
        "pc-2",
        4,
        TurnRole::Assistant,
        "Implemented HttpOnly Redis session cookies.",
        "2026-12-02T10:02:10.000Z",
        Some(&s3.turn_hash),
        Some("openai/gpt-5"),
        None,
        Vec::new(),
        None,
    );

    let primary_head_id = HeadId::new("pc-1", HarnessId::Pi, "main");
    let sibling_head_id = HeadId::new("pc-2", HarnessId::Pi, "fork1");
    let snap_hash = hash_str("pi-multihead-snap");

    let multi_snapshot = HydratedHeadSnapshot {
        session: Session {
            session_id,
            org_id: OrgId::local(),
            project_id,
            display_slug: "design-auth".to_string(),
            title: "Multi-Head Auth Tree".to_string(),
            title_hlc: hlc,
            origin_harness: HarnessId::Pi,
            origin_conversation_id: Some("aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee".to_string()),
            origin_device_id: "pc-1".to_string(),
            visibility: SessionVisibility::Private,
            visibility_hlc: hlc,
            archived: false,
            archived_hlc: hlc,
            created_at: "2026-12-02T10:00:00.000Z".to_string(),
            updated_hlc: hlc,
        },
        head: SessionHead {
            session_id,
            head_id: primary_head_id.clone(),
            owner_device_id: "pc-1".to_string(),
            owner_actor_id: None,
            harness: HarnessId::Pi,
            source_conversation_id: Some("aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee".to_string()),
            head_snapshot_hash: Some(snap_hash.clone()),
            tip_turn_hash: Some(p4.turn_hash.clone()),
            forked_from: None,
            status: HeadStatus::Active,
            turn_count: 4,
            artifact_count: 0,
            has_native_mirror: false,
            native_mirror_hydrated: true,
            native_mirror_redacted: false,
            last_turn_at: Some(p4.created_at.clone()),
            updated_hlc: hlc,
        },
        snapshot: SnapshotObject {
            snapshot_hash: snap_hash,
            session_id,
            head_id: primary_head_id.clone(),
            parent_snapshot_hash: None,
            tip_turn_hash: Some(p4.turn_hash.clone()),
            snapshot_kind: SnapshotKind::HeadLatest,
            checkpoint_name: None,
            context_blob_sha256: None,
            artifacts: Vec::new(),
            pack_hash: None,
            created_at: p4.created_at.clone(),
            hlc,
        },
        turns: vec![t1.clone(), t2.clone(), p3.clone(), p4.clone()],
        artifacts: Vec::new(),
        context_markdown: None,
        extra_heads: vec![HydratedBranchHead {
            head: SessionHead {
                session_id,
                head_id: sibling_head_id,
                owner_device_id: "pc-2".to_string(),
                owner_actor_id: None,
                harness: HarnessId::Pi,
                source_conversation_id: Some("ffffffff-1111-4222-8333-444444444444".to_string()),
                head_snapshot_hash: None,
                tip_turn_hash: Some(s4.turn_hash.clone()),
                forked_from: Some(HeadForkOrigin {
                    head_id: primary_head_id,
                    turn_hash: Some(t2.turn_hash.clone()),
                    snapshot_hash: None,
                    reason: ForkReason::ConcurrentContinuation,
                }),
                status: HeadStatus::Active,
                turn_count: 4,
                artifact_count: 0,
                has_native_mirror: false,
                native_mirror_hydrated: true,
                native_mirror_redacted: false,
                last_turn_at: Some(s4.created_at.clone()),
                updated_hlc: hlc,
            },
            turns: vec![t1.clone(), t2.clone(), s3.clone(), s4.clone()],
        }],
    };

    let restore_res = adapter
        .restore_head(
            &multi_snapshot,
            &RestoreOptions {
                env: Some(dest_env.clone()),
                target_project_path: Some(proj_b.path().to_path_buf()),
                mode: RestoreMode::Native,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(restore_res.mode, RestoreMode::Native);
    let tree_file = restore_res.native_path.expect("native Pi jsonl path");
    assert!(tree_file.is_file());

    // Verify the SINGLE written `.jsonl` file has EXACTLY 2 leaves (sibling + primary)!
    let leaves = list_pi_tree_leaf_ids(&tree_file).unwrap();
    assert_eq!(
        leaves.len(),
        2,
        "expected exactly 2 leaves in single-file multi-head Pi tree, got: {leaves:?}"
    );

    // Leaf 1 (earlier in file) = Sibling Head; Leaf 2 (last in file = active default!) = Primary Head
    let export_opts = ExportOptions {
        env: Some(dest_env.clone()),
        ..Default::default()
    };
    let sibling_branch =
        parse_pi_session_file_at_leaf(&tree_file, Some(&leaves[0]), &export_opts).unwrap();
    let primary_branch =
        parse_pi_session_file_at_leaf(&tree_file, Some(&leaves[1]), &export_opts).unwrap();

    // Verify common prefix is shared (identical native_turn_id for T1 and T2, and BOTH P3 & S3 fork off T2!)
    assert_eq!(primary_branch.turns.len(), 4);
    assert_eq!(sibling_branch.turns.len(), 4);
    assert_eq!(
        primary_branch.turns[0].native_turn_id,
        sibling_branch.turns[0].native_turn_id
    );
    assert_eq!(
        primary_branch.turns[1].native_turn_id,
        sibling_branch.turns[1].native_turn_id
    );
    let fork_node_id = primary_branch.turns[1].native_turn_id.as_deref().unwrap();
    assert_eq!(
        primary_branch.turns[2].native_parent_turn_id.as_deref(),
        Some(fork_node_id)
    );
    assert_eq!(
        sibling_branch.turns[2].native_parent_turn_id.as_deref(),
        Some(fork_node_id)
    );
    assert_ne!(
        primary_branch.turns[2].native_turn_id,
        sibling_branch.turns[2].native_turn_id
    );

    // Verify content on each walked leaf
    assert_eq!(primary_branch.turns[3].content, "Implemented RS256 JWT tokens.");
    assert_eq!(
        sibling_branch.turns[3].content,
        "Implemented HttpOnly Redis session cookies."
    );

    // Verify default `export_session` resumes on the PRIMARY head (placed LAST in the file!)
    let default_reexport = adapter
        .export_session(
            restore_res.conversation_id.as_deref().unwrap(),
            &export_opts,
        )
        .await
        .unwrap();
    assert_eq!(default_reexport.turns.len(), 4);
    assert_eq!(default_reexport.turns[3].content, "Implemented RS256 JWT tokens.");

    // Verify shared trunk turns appear ONLY ONCE in raw JSONL file (zero duplication!)
    let raw_jsonl = fs::read_to_string(&tree_file).unwrap();
    assert_eq!(
        raw_jsonl
            .matches("Shared root prompt: design authentication")
            .count(),
        1
    );
    assert_eq!(
        raw_jsonl
            .matches("Shared plan: compare JWT vs cookie sessions.")
            .count(),
        1
    );

    // Also verify single-head collision guard + target_conversation_id coexistence
    let collision_err = adapter
        .restore_head(
            &multi_snapshot,
            &RestoreOptions {
                env: Some(dest_env.clone()),
                target_project_path: Some(proj_b.path().to_path_buf()),
                force: false,
                ..Default::default()
            },
        )
        .await;
    assert!(collision_err.is_err());

    let derived_id =
        derive_fork_conversation_uuid(HeadId::new("pc-3", HarnessId::Pi, "side").as_str())
            .to_string();
    let coex_res = adapter
        .restore_head(
            &multi_snapshot,
            &RestoreOptions {
                env: Some(dest_env.clone()),
                target_project_path: Some(proj_b.path().to_path_buf()),
                target_conversation_id: Some(derived_id.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(coex_res.conversation_id.as_deref(), Some(derived_id.as_str()));
    assert_ne!(coex_res.native_path.as_ref().unwrap(), &tree_file);
}

// ===========================================================================
// 4. Pi Desktop (#9): WAL pi.sqlite + Dual JSONL + Header-Only SQLite Fallback
//    + DB Backup Preserving Unrelated Tables + Bidirectional Multi-Head Restore
// ===========================================================================

#[tokio::test]
async fn pi_desktop_wal_sqlite_fallback_backup_and_bidirectional_multi_head_restore() {
    let home = TempDir::new().unwrap();
    let proj_a = TempDir::new().unwrap();
    let proj_b = TempDir::new().unwrap();
    let proj_a_str = proj_a.path().to_string_lossy().into_owned();

    let pd_dir = home.path().join(".pi-desktop");
    let sess_dir = pd_dir.join("sessions");
    fs::create_dir_all(&sess_dir).unwrap();

    // Seed WAL-mode pi.sqlite with an unrelated `kv` table plus 2 sessions:
    //   - `pd-full`: has full dual JSONL with thinking + toolCall + toolResult
    //   - `pd-sqlonly`: has header-only JSONL -> MUST fall back to SQLite `messages` + `turns`
    let db_path = pd_dir.join("pi.sqlite");
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE kv (k TEXT PRIMARY KEY, v TEXT);
             INSERT INTO kv VALUES ('theme', 'dark');
             CREATE TABLE projects (id INTEGER PRIMARY KEY, path TEXT NOT NULL UNIQUE, name TEXT NOT NULL, pinned INTEGER NOT NULL DEFAULT 0, created_at INTEGER NOT NULL, last_opened_at INTEGER NOT NULL);
             CREATE TABLE sessions (id TEXT PRIMARY KEY, title TEXT NOT NULL DEFAULT '', project_id INTEGER, provider_id TEXT, model_id TEXT, mode TEXT, thinking_level TEXT, permission_mode TEXT, source TEXT, pinned INTEGER, last_seq INTEGER, created_at INTEGER, updated_at INTEGER);
             CREATE TABLE turns (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, status TEXT NOT NULL, provider_id TEXT, model_id TEXT, error_code TEXT, input_tokens INTEGER NOT NULL DEFAULT 0, output_tokens INTEGER NOT NULL DEFAULT 0, usage_json TEXT, started_at INTEGER NOT NULL, ended_at INTEGER);
             CREATE TABLE messages (mid INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE, session_id TEXT NOT NULL, turn_id TEXT, seq INTEGER NOT NULL, role TEXT NOT NULL, tool_name TEXT, is_error INTEGER NOT NULL DEFAULT 0, text TEXT, created_at INTEGER NOT NULL, UNIQUE(session_id, seq));",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO projects VALUES (1, ?1, 'proj-a', 0, 1764600000000, 1764600010000)",
            [&proj_a_str],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO sessions VALUES ('pd-full', 'Pi Desktop Full Session', 1, 'anthropic', 'claude-sonnet-4', 'agent', 'high', 'inherit', 'native', 0, 3, 1764600000000, 1764600010000)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO sessions VALUES ('pd-sqlonly', 'SQLite Fallback Session', 1, 'openai', 'gpt-5', 'agent', 'off', 'inherit', 'native', 0, 2, 1764600020000, 1764600030000)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO turns VALUES ('tr-sql-1', 'pd-sqlonly', 'completed', 'openai', 'gpt-5', NULL, 210, 88, NULL, 1764600021000, 1764600025000)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages (id, session_id, turn_id, seq, role, tool_name, is_error, text, created_at) VALUES ('m-s-1', 'pd-sqlonly', 'tr-sql-1', 1, 'user', NULL, 0, 'Recover from sqlite', 1764600021000)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages (id, session_id, turn_id, seq, role, tool_name, is_error, text, created_at) VALUES ('m-s-2', 'pd-sqlonly', 'tr-sql-1', 2, 'assistant', NULL, 0, 'Recovered cleanly from SQLite.', 1764600025000)",
            [],
        )
        .unwrap();
    }

    // Header-only JSONL for `pd-sqlonly`
    fs::write(
        sess_dir.join("pd-sqlonly.jsonl"),
        format!(
            "{}\n",
            json!({ "type": "session", "schema": 1, "sessionId": "pd-sqlonly", "cwd": &proj_a_str })
        ),
    )
    .unwrap();

    // Full Format A JSONL for `pd-full`
    fs::write(
        sess_dir.join("pd-full.jsonl"),
        [
            json!({ "type": "session", "schema": 1, "sessionId": "pd-full", "cwd": &proj_a_str }),
            json!({
                "type": "message", "id": "pm1", "timestamp": "2026-12-01T10:00:01.000Z",
                "message": { "role": "user", "content": [{ "type": "text", "text": "Audit database locks" }] }
            }),
            json!({
                "type": "message", "id": "pm2", "timestamp": "2026-12-01T10:00:05.000Z",
                "message": {
                    "role": "assistant",
                    "content": [
                        { "type": "thinking", "thinking": "Check WAL mode snapshot safety." },
                        { "type": "text", "text": "WAL snapshot looks safe." },
                        { "type": "toolCall", "id": "call_pd_1", "name": "sql_check", "arguments": { "pragma": "journal_mode" } }
                    ],
                    "usage": { "input": 180, "output": 60, "totalTokens": 240 },
                    "stopReason": "stop"
                }
            }),
            json!({
                "type": "message", "id": "pm3", "timestamp": "2026-12-01T10:00:06.000Z",
                "message": {
                    "role": "toolResult",
                    "toolCallId": "call_pd_1",
                    "toolName": "sql_check",
                    "content": [{ "type": "text", "text": "wal" }],
                    "isError": false
                }
            }),
        ]
        .iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join("\n")
            + "\n",
    )
    .unwrap();

    let env = AdapterEnv::with_home(home.path()).with_macos(true);
    let adapter = PiDesktopAdapter::new();
    assert!(adapter.detect(&env).await.unwrap().detected);

    let listed = adapter
        .list_sessions(&ListFilter {
            env: Some(env.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(listed.len(), 2);

    // Header-only JSONL falls back to SQLite `messages` + `turns`
    let exp_sql = adapter
        .export_session(
            "pd-sqlonly",
            &ExportOptions {
                env: Some(env.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(exp_sql.turns.len(), 2);
    assert_eq!(exp_sql.turns[0].content, "Recover from sqlite");
    assert_eq!(exp_sql.turns[1].model.as_deref(), Some("gpt-5"));
    assert_eq!(exp_sql.turns[1].usage.as_ref().unwrap().input_tokens, Some(210));

    // Full JSONL export backfills model from DB when missing on assistant msg
    let exp_full = adapter
        .export_session(
            "pd-full",
            &ExportOptions {
                env: Some(env.clone()),
                include_tool_results: false,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(exp_full.turns.len(), 2);
    assert_eq!(exp_full.turns[1].model.as_deref(), Some("claude-sonnet-4"));
    assert_eq!(
        exp_full.turns[1].thinking.as_deref(),
        Some("Check WAL mode snapshot safety.")
    );
    assert_eq!(
        exp_full.turns[1].tool_calls[0].output,
        Some(Value::String("wal".to_string()))
    );

    // Bidirectional native restore into the SAME home (testing DB backup, unrelated `kv` table
    // preservation, collision guard, AND multi-head coexistence!)
    let snap = exported_to_hydrated_snapshot(&exp_full, "main", "pc-1");

    // Collision guard blocks overwriting `pd-full` without force
    let err = adapter
        .restore_head(
            &snap,
            &RestoreOptions {
                env: Some(env.clone()),
                target_project_path: Some(proj_b.path().to_path_buf()),
                target_conversation_id: Some("pd-full".to_string()),
                force: false,
                ..Default::default()
            },
        )
        .await;
    assert!(err.is_err());

    // Restore Head A and Head B onto remapped `proj_b`
    let head_a_id = "22222222-1111-4111-8111-111111111111";
    let head_b_id = "33333333-1111-4111-8111-111111111111";
    let res_a = adapter
        .restore_head(
            &snap,
            &RestoreOptions {
                env: Some(env.clone()),
                target_project_path: Some(proj_b.path().to_path_buf()),
                target_conversation_id: Some(head_a_id.to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(res_a.mode, RestoreMode::Native);
    assert!(res_a.backup_path.as_ref().unwrap().is_file());

    let res_b = adapter
        .restore_head(
            &snap,
            &RestoreOptions {
                env: Some(env.clone()),
                target_project_path: Some(proj_b.path().to_path_buf()),
                target_conversation_id: Some(head_b_id.to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(res_b.conversation_id.as_deref(), Some(head_b_id));

    // Verify unrelated `kv` table survived untouched in `pi.sqlite`
    {
        let conn = Connection::open(&db_path).unwrap();
        let theme: String = conn
            .query_row("SELECT v FROM kv WHERE k = 'theme'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(theme, "dark");
    }

    // Round-trip re-export BOTH coexisting restored heads with remapped `proj_b`
    for cid in [head_a_id, head_b_id] {
        let rt = adapter
            .export_session(
                cid,
                &ExportOptions {
                    env: Some(env.clone()),
                    include_tool_results: false,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(rt.turns.len(), 2);
        assert_eq!(rt.turns[1].thinking.as_deref(), Some("Check WAL mode snapshot safety."));
        assert_eq!(
            rt.turns[1].tool_calls[0].output,
            Some(Value::String("wal".to_string()))
        );
        assert_eq!(
            rt.project_path.as_deref(),
            Some(proj_b.path().to_string_lossy().as_ref())
        );
    }
}

// ===========================================================================
// 5. Kimi CLI (#10): MD5 kimi.json + state.json + context/wire parsing +
//    4-File Atomic Restore + Paired `role:"tool"` + Shell-Metacharacter Guard
// ===========================================================================

#[tokio::test]
async fn kimi_md5_context_wire_four_file_restore_and_shell_id_guard() {
    let home = TempDir::new().unwrap();
    let proj_a = TempDir::new().unwrap();
    let proj_b = TempDir::new().unwrap();
    let proj_a_str = proj_a.path().to_string_lossy().into_owned();
    let env = AdapterEnv::with_home(home.path());

    let kimi_dir = home.path().join(".kimi");
    let wd_hash_a = encode_kimi_work_dir_hash(&env, &proj_a_str, "local");
    assert_eq!(wd_hash_a.len(), 32);

    let sess_dir = kimi_dir.join("sessions").join(&wd_hash_a).join("kimi-sess-01");
    fs::create_dir_all(&sess_dir).unwrap();

    // kimi.json with extra top-level keys (must be preserved on upsert!)
    fs::write(
        kimi_dir.join("kimi.json"),
        json!({
            "theme": "moonshot",
            "work_dirs": [{ "path": &proj_a_str, "kaos": "local", "last_session_id": "kimi-sess-01" }]
        })
        .to_string(),
    )
    .unwrap();

    // state.json with custom_title
    fs::write(
        sess_dir.join("state.json"),
        json!({
            "version": 1,
            "custom_title": "Kimi Optimizer Session",
            "title": "Untitled",
            "archived": false,
            "wire_mtime": 1_764_630_020.5
        })
        .to_string(),
    )
    .unwrap();

    // context.jsonl: _system_prompt, _checkpoint, synthetic CHECKPOINT user prompt, real user,
    // assistant with think + tool_calls, paired role:"tool", and retroactive _usage
    fs::write(
        sess_dir.join("context.jsonl"),
        [
            json!({ "role": "_system_prompt", "content": "You are Kimi CLI." }),
            json!({ "role": "_checkpoint", "id": 0 }),
            json!({ "role": "user", "content": "<system>CHECKPOINT 0</system>" }),
            json!({ "role": "user", "content": "Benchmark FastCDC chunker" }),
            json!({
                "role": "assistant",
                "content": [
                    { "type": "think", "think": "Run release bench on 20MB buffer." },
                    { "type": "text", "text": "Running FastCDC benchmark." }
                ],
                "tool_calls": [{
                    "type": "function",
                    "id": "call_k_1",
                    "function": { "name": "shell", "arguments": "{\"cmd\":\"cargo bench\"}" }
                }]
            }),
            json!({ "role": "tool", "tool_call_id": "call_k_1", "content": "throughput: 1.4 GB/s" }),
            json!({ "role": "_usage", "token_count": 777 }),
        ]
        .iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join("\n")
            + "\n",
    )
    .unwrap();

    // wire.jsonl: supplies timestamps + model name
    fs::write(
        sess_dir.join("wire.jsonl"),
        [
            json!({ "type": "metadata", "protocol_version": "1.3" }),
            json!({ "timestamp": 1_764_630_000.0, "message": { "type": "TurnBegin", "payload": { "user_input": "Benchmark FastCDC chunker" } } }),
            json!({ "timestamp": 1_764_630_005.0, "message": { "type": "StatusUpdate", "payload": { "model": "kimi-k2-thinking" } } }),
            json!({ "timestamp": 1_764_630_010.0, "message": { "type": "TurnEnd", "payload": {} } }),
        ]
        .iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join("\n")
            + "\n",
    )
    .unwrap();

    // Also seed a wire-only session (no context.jsonl) with `"Untitled"` title -> derives from first user text!
    let wire_only_dir = kimi_dir.join("sessions").join(&wd_hash_a).join("kimi-wire-only");
    fs::create_dir_all(&wire_only_dir).unwrap();
    fs::write(
        wire_only_dir.join("state.json"),
        json!({ "title": "Untitled", "archived": true }).to_string(),
    )
    .unwrap();
    fs::write(
        wire_only_dir.join("wire.jsonl"),
        [
            json!({ "type": "metadata", "protocol_version": "1.3" }),
            json!({ "timestamp": 1_764_631_000.0, "message": { "type": "TurnBegin", "payload": { "user_input": "Wire fallback prompt" } } }),
            json!({ "timestamp": 1_764_631_005.0, "message": { "type": "TextPart", "payload": { "text": "Wire fallback answer" } } }),
            json!({ "timestamp": 1_764_631_010.0, "message": { "type": "TurnEnd", "payload": {} } }),
        ]
        .iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join("\n")
            + "\n",
    )
    .unwrap();

    let adapter = KimiAdapter::new();
    assert!(adapter.detect(&env).await.unwrap().detected);

    let listed = adapter
        .list_sessions(&ListFilter {
            env: Some(env.clone()),
            project_path: Some(proj_a_str.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(listed.len(), 2);
    let wire_only_summary = listed
        .iter()
        .find(|s| s.conversation_id == "kimi-wire-only")
        .unwrap();
    assert_eq!(wire_only_summary.title, "Wire fallback prompt");
    assert_eq!(wire_only_summary.status.as_deref(), Some("archived"));

    // Export primary Kimi session & assert every subtle parsing invariant
    let exported = adapter
        .export_session(
            "kimi-sess-01",
            &ExportOptions {
                env: Some(env.clone()),
                include_tool_results: false,
                include_system_messages: false,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(exported.title, "Kimi Optimizer Session");
    assert_eq!(exported.turns.len(), 2);
    assert_eq!(exported.turns[0].content, "Benchmark FastCDC chunker");
    assert_eq!(exported.turns[1].model.as_deref(), Some("kimi-k2-thinking"));
    assert_eq!(
        exported.turns[1].thinking.as_deref(),
        Some("Run release bench on 20MB buffer.")
    );
    assert_eq!(exported.turns[1].tool_calls[0].name, "shell");
    assert_eq!(
        exported.turns[1].tool_calls[0].output,
        Some(Value::String("throughput: 1.4 GB/s".to_string()))
    );
    assert_eq!(
        exported.turns[1].usage.as_ref().unwrap().total_tokens,
        Some(777)
    );

    // Shell-metacharacter & traversal ID rejection
    for bad_id in [
        "foo;rm -rf /",
        "$(whoami)",
        "../escape",
        "a/b",
        "--dangerous-flag",
        "bad id with spaces",
    ] {
        assert!(sanitize_kimi_session_id(bad_id).is_err());
    }

    let snap = exported_to_hydrated_snapshot(&exported, "main", "pc-1");
    let bad_restore = adapter
        .restore_head(
            &snap,
            &RestoreOptions {
                env: Some(env.clone()),
                target_project_path: Some(proj_b.path().to_path_buf()),
                target_conversation_id: Some("pwn;touch_file".to_string()),
                ..Default::default()
            },
        )
        .await;
    assert!(bad_restore.is_err());

    // Native 4-file restore onto remapped `proj_b` + multi-head coexistence
    let res_a = adapter
        .restore_head(
            &snap,
            &RestoreOptions {
                env: Some(env.clone()),
                target_project_path: Some(proj_b.path().to_path_buf()),
                target_conversation_id: Some("kimi-head-a".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(res_a.mode, RestoreMode::Native);

    let wd_hash_b = encode_kimi_work_dir_hash(&env, &proj_b.path().to_string_lossy(), "local");
    let restored_dir_a = kimi_dir.join("sessions").join(&wd_hash_b).join("kimi-head-a");
    assert!(restored_dir_a.join("context.jsonl").is_file());
    assert!(restored_dir_a.join("wire.jsonl").is_file());
    assert!(restored_dir_a.join("state.json").is_file());

    // Verify paired `role:"tool"` line in restored context.jsonl
    let ctx_text = fs::read_to_string(restored_dir_a.join("context.jsonl")).unwrap();
    assert!(ctx_text.contains("\"role\":\"tool\""));
    assert!(ctx_text.contains("throughput: 1.4 GB/s"));

    // Verify kimi.json preserved extra key `theme: "moonshot"` AND upserted proj_b workdir!
    let kimi_json: Value =
        serde_json::from_str(&fs::read_to_string(kimi_dir.join("kimi.json")).unwrap()).unwrap();
    assert_eq!(kimi_json["theme"], "moonshot");
    let work_dirs = kimi_json["work_dirs"].as_array().unwrap();
    assert_eq!(work_dirs.len(), 2);

    // Collision guard rejects duplicate without force
    assert!(adapter
        .restore_head(
            &snap,
            &RestoreOptions {
                env: Some(env.clone()),
                target_project_path: Some(proj_b.path().to_path_buf()),
                target_conversation_id: Some("kimi-head-a".to_string()),
                force: false,
                ..Default::default()
            },
        )
        .await
        .is_err());

    // Sibling head coexists under distinct target_conversation_id
    let res_b = adapter
        .restore_head(
            &snap,
            &RestoreOptions {
                env: Some(env.clone()),
                target_project_path: Some(proj_b.path().to_path_buf()),
                target_conversation_id: Some("kimi-head-b".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(res_b.conversation_id.as_deref(), Some("kimi-head-b"));

    // Round-trip re-export restored head
    let rt = adapter
        .export_session(
            "kimi-head-a",
            &ExportOptions {
                env: Some(env.clone()),
                include_tool_results: false,
                include_system_messages: false,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(rt.title, "Kimi Optimizer Session");
    assert_eq!(rt.turns.len(), 2);
    assert_eq!(rt.turns[1].model.as_deref(), Some("kimi-k2-thinking"));
    assert_eq!(
        rt.turns[1].tool_calls[0].output,
        Some(Value::String("throughput: 1.4 GB/s".to_string()))
    );
    assert_eq!(rt.turns[1].usage.as_ref().unwrap().total_tokens, Some(777));

    // Verify MD5 helper parity directly against RFC 1321 digest
    assert_eq!(md5_hex(b"/tmp/test-kimi"), "cd4ad0b95142bf230266204bd2b3d097");

    // Verify poisoned `source_conversation_id` (shell metacharacters) is NEVER written verbatim
    // when `target_conversation_id` is None — it is replaced by a safe UUIDv4!
    let mut poisoned_snap = snap.clone();
    poisoned_snap.head.source_conversation_id = Some("bad;rm -rf /".to_string());
    let kimi_home_override = TempDir::new().unwrap();
    let kimi_override_env = AdapterEnv::with_home(home.path()).with_env(
        "KIMI_HOME",
        kimi_home_override.path().to_string_lossy().into_owned(),
    );
    let safe_res = adapter
        .restore_head(
            &poisoned_snap,
            &RestoreOptions {
                env: Some(kimi_override_env.clone()),
                target_project_path: Some(proj_b.path().to_path_buf()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let minted_id = safe_res.conversation_id.unwrap();
    assert_ne!(minted_id, "bad;rm -rf /");
    assert!(sanitize_kimi_session_id(&minted_id).is_ok());
    assert!(adapter.detect(&kimi_override_env).await.unwrap().detected);

    // Verify Kimi handoff mode
    let handoff = adapter
        .restore_head(
            &snap,
            &RestoreOptions {
                env: Some(kimi_override_env),
                target_project_path: Some(proj_b.path().to_path_buf()),
                mode: RestoreMode::Handoff,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(handoff.mode, RestoreMode::Handoff);
    assert!(handoff.handoff_path.unwrap().is_file());
    assert!(handoff.launch_command.unwrap().contains("kimi --work-dir"));
}

// ===========================================================================
// 5b. Cross-Harness Pi -> Pi Desktop + Pi Post-Fork-Only Multi-Head Tree +
//     Cursor Corrupt DB & Legacy aichat.chatdata Resilience
// ===========================================================================

#[tokio::test]
async fn cross_harness_pi_to_pi_desktop_and_cursor_aichat_corrupt_resilience() {
    let home = TempDir::new().unwrap();
    let proj = TempDir::new().unwrap();
    let env = AdapterEnv::with_home(home.path()).with_macos(true);

    // 1. Build a 3-head Huma session where extra heads only provide post-fork turns!
    let hlc = Hlc {
        physical_ms: 1_764_640_000_000,
        logical: 1,
        node_id: [0x55; 8],
    };
    let project_id = ProjectId::new("dir-fedcba9876543210").unwrap();
    let session_id = SessionId::deterministic_v7(
        1_764_640_000_000,
        &project_id,
        HarnessId::Pi,
        "three-way-tree",
    );
    let t1 = make_turn(
        session_id,
        HarnessId::Pi,
        "pc-1",
        1,
        TurnRole::User,
        "Root question",
        "2026-12-03T10:00:00.000Z",
        None,
        None,
        None,
        Vec::new(),
        None,
    );
    let t2 = make_turn(
        session_id,
        HarnessId::Pi,
        "pc-1",
        2,
        TurnRole::Assistant,
        "Root answer",
        "2026-12-03T10:00:05.000Z",
        Some(&t1.turn_hash),
        Some("anthropic/claude-sonnet-4"),
        None,
        Vec::new(),
        None,
    );
    let p3 = make_turn(
        session_id,
        HarnessId::Pi,
        "pc-1",
        3,
        TurnRole::User,
        "Primary follow-up",
        "2026-12-03T10:01:00.000Z",
        Some(&t2.turn_hash),
        None,
        None,
        Vec::new(),
        None,
    );
    // Post-fork-only turns (do NOT repeat t1/t2)
    let f1_3 = make_turn(
        session_id,
        HarnessId::Pi,
        "pc-2",
        3,
        TurnRole::User,
        "Fork 1 follow-up",
        "2026-12-03T10:02:00.000Z",
        Some(&t2.turn_hash),
        None,
        None,
        Vec::new(),
        None,
    );
    let f2_3 = make_turn(
        session_id,
        HarnessId::Pi,
        "pc-3",
        3,
        TurnRole::User,
        "Fork 2 follow-up",
        "2026-12-03T10:03:00.000Z",
        Some(&t2.turn_hash),
        None,
        None,
        Vec::new(),
        None,
    );

    let main_hid = HeadId::new("pc-1", HarnessId::Pi, "main");
    let snap_hash = hash_str("three-way-snap");
    let snapshot = HydratedHeadSnapshot {
        session: Session {
            session_id,
            org_id: OrgId::local(),
            project_id,
            display_slug: "three-way".to_string(),
            title: "Three-Way Pi Tree".to_string(),
            title_hlc: hlc,
            origin_harness: HarnessId::Pi,
            origin_conversation_id: None,
            origin_device_id: "pc-1".to_string(),
            visibility: SessionVisibility::Private,
            visibility_hlc: hlc,
            archived: false,
            archived_hlc: hlc,
            created_at: "2026-12-03T10:00:00.000Z".to_string(),
            updated_hlc: hlc,
        },
        head: SessionHead {
            session_id,
            head_id: main_hid.clone(),
            owner_device_id: "pc-1".to_string(),
            owner_actor_id: None,
            harness: HarnessId::Pi,
            source_conversation_id: None,
            head_snapshot_hash: Some(snap_hash.clone()),
            tip_turn_hash: Some(p3.turn_hash.clone()),
            forked_from: None,
            status: HeadStatus::Active,
            turn_count: 3,
            artifact_count: 0,
            has_native_mirror: false,
            native_mirror_hydrated: true,
            native_mirror_redacted: false,
            last_turn_at: Some(p3.created_at.clone()),
            updated_hlc: hlc,
        },
        snapshot: SnapshotObject {
            snapshot_hash: snap_hash,
            session_id,
            head_id: main_hid.clone(),
            parent_snapshot_hash: None,
            tip_turn_hash: Some(p3.turn_hash.clone()),
            snapshot_kind: SnapshotKind::HeadLatest,
            checkpoint_name: None,
            context_blob_sha256: None,
            artifacts: Vec::new(),
            pack_hash: None,
            created_at: p3.created_at.clone(),
            hlc,
        },
        turns: vec![t1, t2.clone(), p3],
        artifacts: Vec::new(),
        context_markdown: None,
        extra_heads: vec![
            HydratedBranchHead {
                head: SessionHead {
                    session_id,
                    head_id: HeadId::new("pc-2", HarnessId::Pi, "f1"),
                    owner_device_id: "pc-2".to_string(),
                    owner_actor_id: None,
                    harness: HarnessId::Pi,
                    source_conversation_id: None,
                    head_snapshot_hash: None,
                    tip_turn_hash: Some(f1_3.turn_hash.clone()),
                    forked_from: Some(HeadForkOrigin {
                        head_id: main_hid.clone(),
                        turn_hash: Some(t2.turn_hash.clone()),
                        snapshot_hash: None,
                        reason: ForkReason::ManualFork,
                    }),
                    status: HeadStatus::Active,
                    turn_count: 1,
                    artifact_count: 0,
                    has_native_mirror: false,
                    native_mirror_hydrated: true,
                    native_mirror_redacted: false,
                    last_turn_at: Some(f1_3.created_at.clone()),
                    updated_hlc: hlc,
                },
                turns: vec![f1_3],
            },
            HydratedBranchHead {
                head: SessionHead {
                    session_id,
                    head_id: HeadId::new("pc-3", HarnessId::Pi, "f2"),
                    owner_device_id: "pc-3".to_string(),
                    owner_actor_id: None,
                    harness: HarnessId::Pi,
                    source_conversation_id: None,
                    head_snapshot_hash: None,
                    tip_turn_hash: Some(f2_3.turn_hash.clone()),
                    forked_from: Some(HeadForkOrigin {
                        head_id: main_hid,
                        turn_hash: Some(t2.turn_hash),
                        snapshot_hash: None,
                        reason: ForkReason::ManualFork,
                    }),
                    status: HeadStatus::Active,
                    turn_count: 1,
                    artifact_count: 0,
                    has_native_mirror: false,
                    native_mirror_hydrated: true,
                    native_mirror_redacted: false,
                    last_turn_at: Some(f2_3.created_at.clone()),
                    updated_hlc: hlc,
                },
                turns: vec![f2_3],
            },
        ],
    };

    let pi = PiAdapter::new();
    let pi_res = pi
        .restore_head(
            &snapshot,
            &RestoreOptions {
                env: Some(env.clone()),
                target_project_path: Some(proj.path().to_path_buf()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let tree_path = pi_res.native_path.unwrap();
    let leaves = list_pi_tree_leaf_ids(&tree_path).unwrap();
    assert_eq!(leaves.len(), 3);

    // Every single one of the 3 leaves must walk back through Root question -> Root answer!
    let exp_opts = ExportOptions {
        env: Some(env.clone()),
        ..Default::default()
    };
    let mut leaf_tips = BTreeSet::new();
    for leaf in &leaves {
        let walked = parse_pi_session_file_at_leaf(&tree_path, Some(leaf), &exp_opts).unwrap();
        assert_eq!(walked.turns.len(), 3);
        assert_eq!(walked.turns[0].content, "Root question");
        assert_eq!(walked.turns[1].content, "Root answer");
        leaf_tips.insert(walked.turns[2].content.clone());
    }
    assert_eq!(
        leaf_tips,
        BTreeSet::from([
            "Fork 1 follow-up".to_string(),
            "Fork 2 follow-up".to_string(),
            "Primary follow-up".to_string(),
        ])
    );

    // 2. Cross-harness restore: Pi snapshot -> Pi Desktop native restore!
    let pi_desktop = PiDesktopAdapter::new();
    let pd_res = pi_desktop
        .restore_head(
            &snapshot,
            &RestoreOptions {
                env: Some(env.clone()),
                target_project_path: Some(proj.path().to_path_buf()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(pd_res.mode, RestoreMode::Native);
    let pd_exp = pi_desktop
        .export_session(pd_res.conversation_id.as_deref().unwrap(), &exp_opts)
        .await
        .unwrap();
    assert_eq!(pd_exp.turns.len(), 3);
    assert_eq!(pd_exp.turns[0].content, "Root question");

    // 3. Cursor legacy aichat.chatdata + corrupt store.db graceful resilience
    let bad_chat = home.path().join(".cursor").join("chats").join("0000").join("corrupt-chat");
    fs::create_dir_all(&bad_chat).unwrap();
    fs::write(bad_chat.join("store.db"), b"corrupt-bytes").unwrap();

    let ws_aichat = home
        .path()
        .join("Library")
        .join("Application Support")
        .join("Cursor")
        .join("User")
        .join("workspaceStorage")
        .join("ws-aichat");
    fs::create_dir_all(&ws_aichat).unwrap();
    fs::write(
        ws_aichat.join("workspace.json"),
        json!({ "folder": path_to_file_url(proj.path()) }).to_string(),
    )
    .unwrap();
    {
        let conn = Connection::open(ws_aichat.join("state.vscdb")).unwrap();
        conn.execute_batch("CREATE TABLE ItemTable (key TEXT PRIMARY KEY, value BLOB);")
            .unwrap();
        conn.execute(
            "INSERT INTO ItemTable VALUES ('workbench.panel.aichat.view.aichat.chatdata', ?1)",
            [json!({
                "tabs": [{
                    "tabId": "aichat-tab-1",
                    "chatTitle": "Legacy AIChat Tab",
                    "timestamp": 1_764_640_000_000_i64,
                    "bubbles": [
                        { "type": "user", "text": "Explain Pin in Rust" },
                        { "type": "ai", "text": "Pin prevents moving self-referential futures.", "modelType": "gpt-4o" }
                    ]
                }]
            })
            .to_string()],
        )
        .unwrap();
    }

    let cursor = CursorAdapter::new();
    let cur_list = cursor
        .list_sessions(&ListFilter {
            env: Some(env.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(cur_list.len(), 1);
    assert_eq!(cur_list[0].conversation_id, "aichat-tab-1");
    let cur_exp = cursor.export_session("aichat-tab-1", &exp_opts).await.unwrap();
    assert_eq!(cur_exp.title, "Legacy AIChat Tab");
    assert_eq!(cur_exp.turns.len(), 2);
    assert_eq!(cur_exp.turns[1].model.as_deref(), Some("gpt-4o"));
}

// ===========================================================================
// 6. Full 10-Adapter Tier 1 Registry + macOS TCC Zero-Syscall Guard
// ===========================================================================

#[tokio::test]
async fn tier1_registry_registers_all_10_unique_harnesses_with_zero_false_positives_and_tcc_safety()
{
    let empty_home = TempDir::new().unwrap();
    let env = AdapterEnv::with_home(empty_home.path()).with_macos(true);

    let list_vec = tier1_adapters(env.clone());
    assert_eq!(list_vec.len(), 10);

    let registry = AdapterRegistry::with_tier1(env.clone());
    assert_eq!(registry.len(), 10);

    let expected_ids: BTreeSet<HarnessId> = HarnessId::TIER1.into_iter().collect();
    let actual_ids: BTreeSet<HarnessId> = registry.ids().into_iter().collect();
    assert_eq!(actual_ids, expected_ids);

    // Every single one of the 10 adapters MUST report `detected: false` on a clean isolated home!
    let detections = registry.detect_all(&env).await;
    assert_eq!(detections.len(), 10);
    for det in &detections {
        assert!(
            !det.detected,
            "false positive detection for {} on empty home: {:?}",
            det.harness, det.data_dir
        );
    }

    // TCC zero-syscall safety: pointing Group B overrides into `~/Documents/...` on macOS
    // must be guarded cleanly without probing or writing into TCC-protected paths!
    let tcc_docs = empty_home.path().join("Documents").join("secret-agent-dir");
    let tcc_env = env
        .clone()
        .with_env("XDG_DATA_HOME", tcc_docs.to_string_lossy().into_owned())
        .with_env("CURSOR_CONFIG_DIR", tcc_docs.to_string_lossy().into_owned())
        .with_env(
            "PI_CODING_AGENT_DIR",
            tcc_docs.to_string_lossy().into_owned(),
        )
        .with_env("PI_DESKTOP_DIR", tcc_docs.to_string_lossy().into_owned())
        .with_env("KIMI_SHARE_DIR", tcc_docs.to_string_lossy().into_owned());

    for harness_id in [
        HarnessId::Opencode,
        HarnessId::Cursor,
        HarnessId::Pi,
        HarnessId::PiDesktop,
        HarnessId::Kimi,
    ] {
        let adapter = registry.get(harness_id).unwrap();
        let det = adapter.detect(&tcc_env).await.unwrap();
        assert!(
            !det.detected,
            "{harness_id} must NOT probe or detect TCC-protected ~/Documents path"
        );
    }
}
