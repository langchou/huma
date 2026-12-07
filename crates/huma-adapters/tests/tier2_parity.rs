//! Golden regression, security, multi-head coexistence, full 34-agent registry,
//! and macOS TCC zero-syscall protection test suite for ALL 24 Tier 2 Pure-Rust Adapters:
//!
//! 1. `zcode` (SQLite + v2 tasks-index + flat fallback + side-chat filter + native restore)
//! 2. `workbuddy` (SQLite + JSONL + soft-delete filter + user_id preservation + native restore)
//! 3. `workbuddy-ai`, `codebuddy` (WorkBuddy JSONL family + `.meta.json` + native restore)
//! 4. `claude-desktop`, `qoder`, `qoder-cn` (Claude JSONL family + native restore)
//! 5. `omp`, `stepcode`, `raft`, `cindy` (Pi v3 tree JSONL family + `step` collision guard + native restore)
//! 6. `cline`
//! 7. `droid`
//! 8. `grok`
//! 9. `dsh` (plain `.jsonl` + native pure-Rust `.jsonl.zst` zstd decompression!)
//! 10. `hermes` (WAL-safe read-only SQLite main + profiles)
//! 11. `devin` (SQLite + `log.jsonl` merge)
//! 12. `minimax-code` (multi-part `messages*.jsonl` + `session.json`)
//! 13. `dim`, `liveagent`, `alma`, `openmausbot`, `catpaw` (Secondary apps + corrupt SQLite safety)
//! 14. `t3code` (T3 Code v2 + legacy v1 SQLite WAL, lineage/subagent/handoff filtering, worktree/branch, TokenUsage & handoff)

use huma_adapters::tier2::{
    encode_workbuddy_project_path, encode_zcode_project_id, normalize_zcode_session_id,
    read_workbuddy_sessions_db, tier2_adapters, ClaudeFamilyAdapter, ClineAdapter, DevinAdapter,
    DroidAdapter, DshAdapter, GrokAdapter, HermesAdapter, LiveAgentAdapter, MiniMaxCodeAdapter,
    PiFamilyAdapter, SecondarySqliteAdapter, T3CodeAdapter, WorkBuddyAdapter,
    WorkBuddyFamilyAdapter, ZcodeAdapter,
};
use huma_adapters::{
    AdapterEnv, AdapterError, AdapterRegistry, ExportOptions, ExportedSession, HarnessAdapter,
    HydratedHeadSnapshot, ListFilter, RestoreMode, RestoreOptions,
};
use huma_core::hlc::Hlc;
use huma_core::ids::{
    derive_fork_conversation_uuid, ContentHash, HarnessId, HeadId, OrgId, ProjectId, SessionId,
};
use huma_core::model::{
    HeadStatus, Session, SessionHead, SessionVisibility, SnapshotKind, SnapshotObject, TurnObject,
    TurnRole, TurnStatus, TurnType,
};
use rusqlite::Connection;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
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

fn exported_to_hydrated_snapshot(
    exported: &ExportedSession,
    head_branch: &str,
    device_id: &str,
) -> HydratedHeadSnapshot {
    let hlc = Hlc {
        physical_ms: 1_764_600_000_000,
        logical: 1,
        node_id: [0x44; 8],
    };
    let project_id = ProjectId::new("dir-tier2parity00001").unwrap();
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

fn make_minimal_snapshot(harness: HarnessId, conv_id: &str, title: &str) -> HydratedHeadSnapshot {
    let exported = ExportedSession {
        harness,
        conversation_id: conv_id.to_string(),
        title: title.to_string(),
        project_path: Some("/tmp/demo-proj".to_string()),
        workspace_paths: vec!["/tmp/demo-proj".to_string()],
        code_commit_sha: None,
        code_branch: None,
        tags: vec![harness.as_str().to_string()],
        created_at: "2026-12-01T10:00:00.000Z".to_string(),
        updated_at: "2026-12-01T10:05:00.000Z".to_string(),
        turns: vec![
            huma_adapters::ExportedTurn {
                step_index: Some(1),
                role: TurnRole::User,
                turn_type: TurnType::Message,
                content: format!("Continue work for {title}"),
                thinking: None,
                tool_calls: Vec::new(),
                model: None,
                status: TurnStatus::Completed,
                usage: None,
                code_provenance: None,
                created_at: "2026-12-01T10:00:01.000Z".to_string(),
                native_turn_id: None,
                native_parent_turn_id: None,
                metadata: None,
            },
            huma_adapters::ExportedTurn {
                step_index: Some(2),
                role: TurnRole::Assistant,
                turn_type: TurnType::Message,
                content: "Ready to proceed.".to_string(),
                thinking: Some("Checked session context.".to_string()),
                tool_calls: Vec::new(),
                model: Some("test-model-v2".to_string()),
                status: TurnStatus::Completed,
                usage: None,
                code_provenance: None,
                created_at: "2026-12-01T10:00:05.000Z".to_string(),
                native_turn_id: None,
                native_parent_turn_id: None,
                metadata: None,
            },
        ],
        artifacts: Vec::new(),
        context_markdown: Some(format!("# {title}\n")),
        metadata: None,
    };
    exported_to_hydrated_snapshot(&exported, "main", "pc-test")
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

fn percent_encode_uri_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

const ALL_24_TIER2: [HarnessId; 24] = [
    HarnessId::Zcode,
    HarnessId::Workbuddy,
    HarnessId::WorkbuddyAi,
    HarnessId::Codebuddy,
    HarnessId::ClaudeDesktop,
    HarnessId::Qoder,
    HarnessId::QoderCn,
    HarnessId::Omp,
    HarnessId::Stepcode,
    HarnessId::Raft,
    HarnessId::Cindy,
    HarnessId::Cline,
    HarnessId::Droid,
    HarnessId::Grok,
    HarnessId::Dsh,
    HarnessId::Hermes,
    HarnessId::Devin,
    HarnessId::MinimaxCode,
    HarnessId::Dim,
    HarnessId::Liveagent,
    HarnessId::Alma,
    HarnessId::Openmausbot,
    HarnessId::Catpaw,
    HarnessId::T3code,
];

// ===========================================================================
// 1. Full 34-Agent Registry Parity & Zero False Positives on Clean Home
// ===========================================================================

#[tokio::test]
async fn registry_with_all_defaults_registers_exact_34_unique_harnesses_with_zero_false_positives() {
    let empty_home = TempDir::new().unwrap();
    let env = AdapterEnv::with_home(empty_home.path()).with_macos(true);

    // 1. tier2_adapters returns exactly 24 unique Tier 2 harnesses disjoint from Tier 1
    let t2_vec = tier2_adapters(env.clone());
    assert_eq!(t2_vec.len(), 24);
    let t2_ids: BTreeSet<HarnessId> = t2_vec.iter().map(|a| a.id()).collect();
    assert_eq!(t2_ids.len(), 24, "duplicate HarnessId in tier2_adapters");
    let expected_t2: BTreeSet<HarnessId> = ALL_24_TIER2.into_iter().collect();
    assert_eq!(t2_ids, expected_t2);

    // 2. AdapterRegistry::with_all_defaults registers ALL 34 harnesses (HarnessId::ALL minus Manual)
    let registry = AdapterRegistry::with_all_defaults(env.clone());
    assert_eq!(registry.len(), 34);

    let expected_34: BTreeSet<HarnessId> = HarnessId::ALL
        .into_iter()
        .filter(|h| *h != HarnessId::Manual)
        .collect();
    let actual_34: BTreeSet<HarnessId> = registry.ids().into_iter().collect();
    assert_eq!(expected_34.len(), 34);
    assert_eq!(actual_34, expected_34);
    assert!(!registry.contains(HarnessId::Manual));

    // 3. Hermetic clean home: EVERY SINGLE ONE of the 34 adapters MUST report detected == false
    let detections = registry.detect_all(&env).await;
    assert_eq!(detections.len(), 34);
    for det in &detections {
        assert!(
            !det.detected,
            "false positive detection for {} on clean isolated home: {:?}",
            det.harness, det.data_dir
        );
    }
}

// ===========================================================================
// 2. ZCode (#1): SQLite WAL + v2 Tasks Index + Flat Fallback + Side-Chat Filter
//    + Native Restore + Multi-Head Coexistence + Shell ID Security + Handoff
// ===========================================================================

#[tokio::test]
async fn zcode_sqlite_wal_flat_fallback_native_restore_multihead_and_security() {
    let home_a = TempDir::new().unwrap();
    let home_b = TempDir::new().unwrap();
    let proj_a = TempDir::new().unwrap();
    let proj_b = TempDir::new().unwrap();
    let env_a = AdapterEnv::with_home(home_a.path()).with_macos(true);
    let env_b = AdapterEnv::with_home(home_b.path()).with_macos(true);
    let proj_a_str = proj_a.path().to_string_lossy().into_owned();
    let proj_b_str = proj_b.path().to_string_lossy().into_owned();

    let session_id = "sess_74ff8c6a-52fe-4ae6-93f8-a3ea28e3a4e4";
    let side_chat_id = "sess_99999999-52fe-4ae6-93f8-a3ea28e3a4e4";
    let child_id = "sess_88888888-52fe-4ae6-93f8-a3ea28e3a4e4";

    let cli_db_dir_a = home_a.path().join(".zcode/cli/db");
    fs::create_dir_all(&cli_db_dir_a).unwrap();
    let db_a_path = cli_db_dir_a.join("db.sqlite");

    // Seed WAL-mode ZCode SQLite database with main session, side-chat, parent_id child, and cancelled stub
    {
        let conn = Connection::open(&db_a_path).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE session (
                id text primary key,
                project_id text not null,
                workspace_id text,
                parent_id text,
                slug text not null,
                directory text not null,
                path text,
                title text not null,
                version text not null,
                permission text,
                time_created integer not null,
                time_updated integer not null,
                time_archived integer,
                task_type text not null default 'interactive',
                title_source text not null default 'first_input',
                trace_id text
             );
             CREATE TABLE message (
                id text primary key,
                session_id text not null,
                time_created integer not null,
                time_updated integer not null,
                data text not null,
                sequence integer
             );
             CREATE TABLE part (
                id text primary key,
                message_id text not null,
                session_id text not null,
                time_created integer not null,
                time_updated integer not null,
                data text not null,
                sequence integer
             );",
        )
        .unwrap();

        let t0: i64 = 1_764_586_800_000;
        let t1: i64 = 1_764_586_815_000;
        let enc_proj = encode_zcode_project_id(&env_a, proj_a.path());

        conn.execute(
            "INSERT INTO session (id, project_id, parent_id, slug, directory, path, title, version, time_created, time_updated, task_type)
             VALUES (?1, ?2, NULL, ?1, ?3, ?3, 'Passkey WebAuthn Verification', '0.16.9', ?4, ?5, 'interactive')",
            rusqlite::params![session_id, enc_proj, proj_a_str, t0, t1],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session (id, project_id, parent_id, slug, directory, path, title, version, time_created, time_updated, task_type)
             VALUES (?1, ?2, NULL, ?1, ?3, ?3, 'Side chat', '0.16.9', ?4, ?5, 'selection_side_chat')",
            rusqlite::params![side_chat_id, enc_proj, proj_a_str, t0, t1],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session (id, project_id, parent_id, slug, directory, path, title, version, time_created, time_updated, task_type)
             VALUES (?1, ?2, ?3, ?1, ?4, ?4, 'Subagent child', '0.16.9', ?5, ?6, 'interactive')",
            rusqlite::params![child_id, enc_proj, session_id, proj_a_str, t0, t1],
        )
        .unwrap();

        // Messages for side_chat and child so they have non-empty turns
        for sid in [side_chat_id, child_id] {
            conn.execute(
                "INSERT INTO message VALUES (?1, ?2, ?3, ?3, ?4, 0)",
                rusqlite::params![
                    format!("msg_{sid}"),
                    sid,
                    t0,
                    json!({ "role": "user", "time": { "created": t0 } }).to_string()
                ],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO part VALUES (?1, ?2, ?3, ?4, ?4, ?5, 0)",
                rusqlite::params![
                    format!("part_{sid}"),
                    format!("msg_{sid}"),
                    sid,
                    t0,
                    json!({ "type": "text", "text": "Subagent prompt" }).to_string()
                ],
            )
            .unwrap();
        }

        // Main session user turn
        conn.execute(
            "INSERT INTO message VALUES ('msg_u1', ?1, ?2, ?2, ?3, 0)",
            rusqlite::params![
                session_id,
                t0,
                json!({
                    "role": "user",
                    "time": { "created": t0 },
                    "agent": "zcode-agent",
                    "contextSnapshot": { "envInfo": { "cwd": proj_a_str } }
                })
                .to_string()
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part VALUES ('part_u1', 'msg_u1', ?1, ?2, ?2, ?3, 0)",
            rusqlite::params![
                session_id,
                t0,
                json!({
                    "type": "text",
                    "text": "Verify WebAuthn RP ID hash and counter replay protection."
                })
                .to_string()
            ],
        )
        .unwrap();

        // Cancelled empty retry stub (should be skipped cleanly)
        conn.execute(
            "INSERT INTO message VALUES ('msg_cancelled', ?1, ?2, ?2, ?3, 1)",
            rusqlite::params![
                session_id,
                t0 + 100,
                json!({
                    "role": "assistant",
                    "error": {
                        "name": "AiSdkModelAdapterError",
                        "data": { "message": "Cancelled", "attribution": { "reason": "cancelled" } }
                    }
                })
                .to_string()
            ],
        )
        .unwrap();

        // Completed assistant turn with reasoning + tool + text + tokens
        conn.execute(
            "INSERT INTO message VALUES ('msg_a1', ?1, ?2, ?2, ?3, 2)",
            rusqlite::params![
                session_id,
                t1,
                json!({
                    "role": "assistant",
                    "time": { "created": t1, "completed": t1 },
                    "parentID": "msg_u1",
                    "modelId": "glm-5-coding",
                    "providerId": "zhipu",
                    "path": { "cwd": proj_a_str, "root": proj_a_str },
                    "tokens": {
                        "total": 12400,
                        "input": 11900,
                        "output": 500,
                        "cache": { "read": 8000, "write": 0 }
                    },
                    "finish": "stop"
                })
                .to_string()
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part VALUES ('part_a1_r', 'msg_a1', ?1, ?2, ?2, ?3, 0)",
            rusqlite::params![
                session_id,
                t1,
                json!({ "type": "reasoning", "text": "RP ID hash must equal SHA-256(rpId)." })
                    .to_string()
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part VALUES ('part_a1_tool', 'msg_a1', ?1, ?2, ?2, ?3, 1)",
            rusqlite::params![
                session_id,
                t1,
                json!({
                    "type": "tool",
                    "callID": "call_zcode_99",
                    "tool": "Bash",
                    "state": {
                        "status": "completed",
                        "input": { "command": "cargo test webauthn" },
                        "output": "4 pass, 0 fail"
                    }
                })
                .to_string()
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part VALUES ('part_a1_text', 'msg_a1', ?1, ?2, ?2, ?3, 2)",
            rusqlite::params![
                session_id,
                t1,
                json!({
                    "type": "text",
                    "text": "Added SHA-256 RP ID verification and monotonic signCount enforcement."
                })
                .to_string()
            ],
        )
        .unwrap();
    }

    // Flat JSONL fallback session + malformed line resilience
    let flat_dir = home_a.path().join(".zcode/sessions");
    fs::create_dir_all(&flat_dir).unwrap();
    fs::write(
        flat_dir.join("flat_demo.jsonl"),
        format!(
            "{{corrupt-json\n{}\n{}\n",
            json!({ "role": "user", "cwd": proj_a_str, "title": "Flat ZCode Fallback", "content": "Check flat session", "timestamp": "2026-12-01T09:00:00.000Z" }),
            json!({ "role": "assistant", "model": "glm-5", "content": "Flat session parsed!", "timestamp": "2026-12-01T09:00:05.000Z" })
        ),
    )
    .unwrap();

    let adapter = ZcodeAdapter::new();
    assert!(adapter.detect(&env_a).await.unwrap().detected);
    assert!(!adapter.detect(&env_b).await.unwrap().detected);

    // Default listing skips parent_id and selection_side_chat; keeps main SQLite + flat fallback
    let list_default = adapter
        .list_sessions(&ListFilter {
            env: Some(env_a.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    let default_ids: BTreeSet<String> = list_default
        .iter()
        .map(|s| s.conversation_id.clone())
        .collect();
    assert_eq!(
        default_ids,
        BTreeSet::from([session_id.to_string(), "sess_flat_demo".to_string()])
    );

    // include_subagents: true exposes side_chat and parent_id child sessions too!
    let list_all = adapter
        .list_sessions(&ListFilter {
            env: Some(env_a.clone()),
            include_subagents: true,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(list_all.len(), 4);

    // Export main SQLite session + flat fallback session
    // 1. With include_system_messages: false, cancelled empty retry stub is skipped cleanly (2 turns)
    let exp_opts_a = ExportOptions {
        env: Some(env_a.clone()),
        include_system_messages: false,
        include_tool_results: false,
        ..Default::default()
    };
    let exported = adapter.export_session(session_id, &exp_opts_a).await.unwrap();
    assert_eq!(exported.title, "Passkey WebAuthn Verification");
    assert_eq!(exported.turns.len(), 2);
    assert_eq!(exported.turns[1].model.as_deref(), Some("glm-5-coding"));
    assert!(exported.turns[1]
        .thinking
        .as_deref()
        .unwrap()
        .contains("SHA-256(rpId)"));
    assert_eq!(exported.turns[1].tool_calls[0].name, "Bash");
    assert_eq!(
        exported.turns[1].tool_calls[0].output,
        Some(json!("4 pass, 0 fail"))
    );
    assert_eq!(
        exported.turns[1].usage.as_ref().unwrap().cache_read_tokens,
        Some(8000)
    );

    // 2. With include_system_messages: true, cancelled empty stub surfaces as [Error: Cancelled]
    let exported_with_sys = adapter
        .export_session(
            session_id,
            &ExportOptions {
                env: Some(env_a.clone()),
                include_system_messages: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(exported_with_sys.turns.len(), 3);
    assert_eq!(exported_with_sys.turns[1].status, TurnStatus::Cancelled);
    assert_eq!(exported_with_sys.turns[1].content, "[Error: Cancelled]");

    let flat_exp = adapter
        .export_session("sess_flat_demo", &exp_opts_a)
        .await
        .unwrap();
    assert_eq!(flat_exp.title, "Flat ZCode Fallback");
    assert_eq!(flat_exp.turns.len(), 2);

    // Pre-seed Machine B with existing cli/db/db.sqlite + v2/ directory to verify backup & v2 task index sync
    fs::create_dir_all(home_b.path().join(".zcode/cli/db")).unwrap();
    fs::create_dir_all(home_b.path().join(".zcode/v2")).unwrap();
    {
        let db_b_init = Connection::open(home_b.path().join(".zcode/cli/db/db.sqlite")).unwrap();
        db_b_init
            .execute_batch("CREATE TABLE IF NOT EXISTS local_setting (k text primary key);")
            .unwrap();
    }

    // Native restore onto Machine B
    let snap = exported_to_hydrated_snapshot(&exported, "main", "mac-a");
    let res = adapter
        .restore_head(
            &snap,
            &RestoreOptions {
                env: Some(env_b.clone()),
                target_project_path: Some(proj_b.path().to_path_buf()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(res.mode, RestoreMode::Native);
    assert_eq!(res.conversation_id.as_deref(), Some(session_id));
    assert!(res.backup_path.as_ref().is_some_and(|p| p.is_file()));
    assert!(res
        .launch_command
        .as_deref()
        .unwrap()
        .contains(&format!("zcode --resume {session_id}")));

    // Verify v2/tasks-index.sqlite populated
    {
        let v2_db = Connection::open(home_b.path().join(".zcode/v2/tasks-index.sqlite")).unwrap();
        let (tid, title): (String, String) = v2_db
            .query_row(
                "SELECT task_id, title FROM tasks WHERE task_id = ?1",
                [session_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(tid, session_id);
        assert_eq!(title, "Passkey WebAuthn Verification");
    }

    // Round-trip re-export on Machine B
    let exp_opts_b = ExportOptions {
        env: Some(env_b.clone()),
        ..Default::default()
    };
    let exported_b = adapter.export_session(session_id, &exp_opts_b).await.unwrap();
    assert_eq!(exported_b.turns.len(), 2);
    assert_eq!(exported_b.turns[1].model.as_deref(), Some("glm-5-coding"));
    assert_eq!(exported_b.turns[1].tool_calls[0].name, "Bash");
    assert_eq!(
        exported_b.turns[1].usage.as_ref().unwrap().input_tokens,
        Some(11900)
    );

    // Collision guard without force; succeeds with force
    assert!(adapter
        .restore_head(
            &snap,
            &RestoreOptions {
                env: Some(env_b.clone()),
                target_project_path: Some(proj_b.path().to_path_buf()),
                ..Default::default()
            },
        )
        .await
        .is_err());
    assert!(adapter
        .restore_head(
            &snap,
            &RestoreOptions {
                env: Some(env_b.clone()),
                target_project_path: Some(proj_b.path().to_path_buf()),
                force: true,
                ..Default::default()
            },
        )
        .await
        .is_ok());

    // Multi-head coexistence via target_conversation_id (no overwrite of parent head!)
    let fork_id = format!(
        "sess_{}",
        derive_fork_conversation_uuid(HeadId::new("pc-b", HarnessId::Zcode, "fork-1"))
    );
    let fork_res = adapter
        .restore_head(
            &snap,
            &RestoreOptions {
                env: Some(env_b.clone()),
                target_project_path: Some(proj_b.path().to_path_buf()),
                target_conversation_id: Some(fork_id.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(fork_res.conversation_id.as_deref(), Some(fork_id.as_str()));

    let listed_b = adapter
        .list_sessions(&ListFilter {
            env: Some(env_b.clone()),
            project_path: Some(proj_b_str.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(listed_b.len(), 2, "parent + fork head must both coexist in ZCode DB");

    // Handoff mode
    let handoff = adapter
        .restore_head(
            &snap,
            &RestoreOptions {
                env: Some(env_b.clone()),
                target_project_path: Some(proj_b.path().to_path_buf()),
                mode: RestoreMode::Handoff,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(handoff.mode, RestoreMode::Handoff);
    assert!(handoff.launch_command.as_deref().unwrap().contains("zcode -p"));
    assert!(handoff.handoff_path.as_ref().unwrap().is_file());

    // Security hardening: unsafe IDs rejected/replaced cleanly
    for bad in [
        "sess_foo;touch_pwn",
        "sess_foo$(id)",
        "sess_../escape",
        "sess_a..b",
    ] {
        let safe = normalize_zcode_session_id(Some(bad));
        assert!(safe.starts_with("sess_"));
        assert_ne!(safe, bad);
        assert!(!safe.contains(';'));
        assert!(!safe.contains('$'));
        assert!(!safe.contains(".."));
    }
}

// ===========================================================================
// 3. WorkBuddy (#2): WAL SQLite + JSONL + Soft-Delete + Signed-in user_id
//    + Structured Tool Output + Multi-Head Coexistence + Handoff
// ===========================================================================

#[tokio::test]
async fn workbuddy_wal_sqlite_jsonl_soft_delete_native_restore_and_multihead() {
    let home_a = TempDir::new().unwrap();
    let home_b = TempDir::new().unwrap();
    let proj_a = TempDir::new().unwrap();
    let proj_b = TempDir::new().unwrap();
    let env_a = AdapterEnv::with_home(home_a.path()).with_macos(true);
    let env_b = AdapterEnv::with_home(home_b.path()).with_macos(true);
    let proj_a_str = proj_a.path().to_string_lossy().into_owned();
    let proj_b_str = proj_b.path().to_string_lossy().into_owned();

    let wb_dir_a = home_a.path().join(".workbuddy");
    let wb_dir_b = home_b.path().join(".workbuddy");
    let wb_proj_a = wb_dir_a
        .join("projects")
        .join(encode_workbuddy_project_path(&env_a, proj_a.path()));
    fs::create_dir_all(&wb_proj_a).unwrap();
    fs::create_dir_all(&wb_dir_b).unwrap();

    let active_id = "2675e2b4-0140-453b-8afc-429bebd36ca1";
    let deleted_id = "b43dd0c2-b9fd-4c8f-ae95-e5d9d2943c82";

    {
        let conn = Connection::open(wb_dir_a.join("workbuddy.db")).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE sessions (
                id TEXT PRIMARY KEY,
                cwd TEXT NOT NULL,
                user_id TEXT NOT NULL,
                title TEXT,
                custom_title TEXT,
                status TEXT NOT NULL DEFAULT 'Completed',
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                deleted_at INTEGER,
                is_playground INTEGER NOT NULL DEFAULT 0,
                source_mode TEXT,
                mode TEXT,
                model TEXT,
                last_activity_at INTEGER,
                transport TEXT NOT NULL DEFAULT 'local',
                unread INTEGER NOT NULL DEFAULT 0,
                space_id TEXT
             );
             CREATE TABLE workspaces (path TEXT PRIMARY KEY, last_opened_at INTEGER NOT NULL);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO sessions (id, cwd, user_id, title, status, created_at, updated_at, deleted_at, mode, model, last_activity_at, transport)
             VALUES (?1, ?2, 'user-a', 'Courseware Sync Architecture', 'completed', 1782812074852, 1782812889502, NULL, 'craft', 'kimi-k3-2', 1782812889502, 'local')",
            rusqlite::params![active_id, proj_a_str],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO sessions (id, cwd, user_id, title, status, created_at, updated_at, deleted_at, mode, model, last_activity_at, transport)
             VALUES (?1, ?2, 'user-a', 'Deleted Draft', 'completed', 1782811000000, 1782811500000, 1782811600000, 'craft', 'kimi-k3-2', 1782811500000, 'local')",
            rusqlite::params![deleted_id, proj_a_str],
        )
        .unwrap();
    }

    // Sibling rollback file must be ignored
    fs::write(
        wb_proj_a.join(format!("{active_id}.file-rollback.jsonl")),
        "{\"snapshot\":\"ignore-me\"}\n",
    )
    .unwrap();
    fs::write(
        wb_proj_a.join(format!("{deleted_id}.jsonl")),
        format!(
            "{}\n",
            json!({
                "id": "del-1",
                "timestamp": 1782811000000_i64,
                "type": "message",
                "role": "user",
                "content": [{ "type": "input_text", "text": "Soft deleted" }],
                "sessionId": deleted_id,
                "cwd": proj_a_str
            })
        ),
    )
    .unwrap();
    fs::write(
        wb_proj_a.join(format!("{active_id}.jsonl")),
        [
            json!({
                "type": "session-meta",
                "id": "meta-1",
                "sessionId": active_id,
                "timestamp": 1782812074852_i64,
                "meta": { "codebuddy.ai/hostKind": "workbuddy" }
            })
            .to_string(),
            json!({
                "id": "wb-u1",
                "timestamp": 1782812074921_i64,
                "type": "message",
                "role": "user",
                "content": [{ "type": "input_text", "text": "Add conflict-free CRDT sync for lesson slides." }],
                "sessionId": active_id,
                "cwd": proj_a_str
            })
            .to_string(),
            // Empty incomplete retry stub (must be skipped)
            json!({
                "id": "wb-stub",
                "parentId": "wb-u1",
                "timestamp": 1782812075100_i64,
                "type": "message",
                "role": "assistant",
                "status": "incomplete",
                "content": [{ "type": "output_text", "text": "" }],
                "sessionId": active_id,
                "cwd": proj_a_str
            })
            .to_string(),
            json!({
                "timestamp": 1782812077442_i64,
                "type": "ai-title",
                "aiTitle": "Courseware Sync Architecture",
                "sessionId": active_id,
                "cwd": proj_a_str
            })
            .to_string(),
            json!({
                "id": "wb-r1",
                "parentId": "wb-u1",
                "timestamp": 1782812080000_i64,
                "type": "reasoning",
                "content": [],
                "rawContent": [{ "type": "reasoning_text", "text": "Inspect slide schema before choosing Yjs map structure." }],
                "providerData": { "model": "kimi-k3-2", "agent": "craft" },
                "sessionId": active_id,
                "cwd": proj_a_str
            })
            .to_string(),
            json!({
                "id": "wb-fc1",
                "parentId": "wb-r1",
                "timestamp": 1782812082000_i64,
                "type": "function_call",
                "callId": "call_wb_schema",
                "name": "read_file",
                "arguments": "{\"path\":\"src/slides.ts\"}",
                "providerData": { "model": "kimi-k3-2", "agent": "craft" },
                "message": { "usage": { "input_tokens": 4200, "output_tokens": 90, "cache_read_input_tokens": 3800, "total_tokens": 4290 } },
                "sessionId": active_id,
                "cwd": proj_a_str
            })
            .to_string(),
            json!({
                "id": "wb-fcr1",
                "parentId": "wb-fc1",
                "timestamp": 1782812083000_i64,
                "type": "function_call_result",
                "name": "read_file",
                "callId": "call_wb_schema",
                "status": "completed",
                "output": { "text": "export interface Slide { id: string; }" },
                "sessionId": active_id,
                "cwd": proj_a_str
            })
            .to_string(),
            json!({
                "id": "wb-a1",
                "parentId": "wb-fcr1",
                "timestamp": 1782812095000_i64,
                "type": "message",
                "role": "assistant",
                "status": "completed",
                "content": [{ "type": "output_text", "text": "Modeled each Slide as a Y.Map keyed by slide.id." }],
                "providerData": { "model": "kimi-k3-2", "agent": "craft" },
                "message": { "usage": { "input_tokens": 4600, "output_tokens": 175, "cache_read_input_tokens": 4100, "total_tokens": 4775 } },
                "sessionId": active_id,
                "cwd": proj_a_str
            })
            .to_string(),
        ]
        .join("\n")
            + "\n",
    )
    .unwrap();

    // Seed Machine B with existing signed-in user_id
    {
        let conn_b = Connection::open(wb_dir_b.join("workbuddy.db")).unwrap();
        conn_b
            .execute_batch(
                "CREATE TABLE sessions (
                    id TEXT PRIMARY KEY,
                    cwd TEXT NOT NULL,
                    user_id TEXT NOT NULL,
                    title TEXT,
                    custom_title TEXT,
                    status TEXT NOT NULL DEFAULT 'Completed',
                    created_at INTEGER NOT NULL,
                    updated_at INTEGER NOT NULL,
                    deleted_at INTEGER,
                    is_playground INTEGER NOT NULL DEFAULT 0,
                    source_mode TEXT,
                    mode TEXT,
                    model TEXT,
                    last_activity_at INTEGER,
                    transport TEXT NOT NULL DEFAULT 'local',
                    unread INTEGER NOT NULL DEFAULT 0,
                    space_id TEXT
                );
                CREATE TABLE workspaces (path TEXT PRIMARY KEY, last_opened_at INTEGER NOT NULL);
                INSERT INTO sessions (id, cwd, user_id, title, status, created_at, updated_at, transport)
                VALUES ('existing-b', '/tmp/other', 'signed-in-user-b', 'Existing', 'completed', 1780000000000, 1780000000000, 'local');",
            )
            .unwrap();
    }

    let adapter = WorkBuddyAdapter::new();
    assert!(adapter.detect(&env_a).await.unwrap().detected);

    let list_a = adapter
        .list_sessions(&ListFilter {
            env: Some(env_a.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(list_a.len(), 1, "soft-deleted session must be filtered out");
    assert_eq!(list_a[0].conversation_id, active_id);

    let exported_a = adapter
        .export_session(
            active_id,
            &ExportOptions {
                env: Some(env_a.clone()),
                include_tool_results: false,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(exported_a.turns.len(), 3);
    assert!(exported_a.turns[1]
        .thinking
        .as_deref()
        .unwrap()
        .contains("Yjs map structure"));
    assert_eq!(
        exported_a.turns[1].tool_calls[0].output,
        Some(json!({ "text": "export interface Slide { id: string; }" }))
    );
    let usage_a = exported_a.turns[2].usage.as_ref().unwrap();
    assert_eq!(usage_a.input_tokens, Some(500));
    assert_eq!(usage_a.output_tokens, Some(175));
    assert_eq!(usage_a.cache_read_tokens, Some(4100));
    assert_eq!(usage_a.total_tokens, Some(4775));

    // Native restore onto Machine B
    let snap = exported_to_hydrated_snapshot(&exported_a, "main", "mac-a");
    let res = adapter
        .restore_head(
            &snap,
            &RestoreOptions {
                env: Some(env_b.clone()),
                target_project_path: Some(proj_b.path().to_path_buf()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(res.mode, RestoreMode::Native);
    assert_eq!(res.conversation_id.as_deref(), Some(active_id));
    assert!(res.backup_path.as_ref().is_some_and(|p| p.is_file()));

    // Verify Machine B workbuddy.db preserved signed-in-user-b
    let db_rows_b = read_workbuddy_sessions_db(&env_b, &wb_dir_b);
    let restored_row = db_rows_b.iter().find(|r| r.id == active_id).unwrap();
    assert_eq!(restored_row.user_id, "signed-in-user-b");
    assert_eq!(restored_row.cwd.as_deref(), Some(proj_b_str.as_str()));
    assert!(!restored_row.is_deleted);

    // Round-trip re-export on Machine B
    let exported_b = adapter
        .export_session(
            active_id,
            &ExportOptions {
                env: Some(env_b.clone()),
                include_tool_results: false,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(exported_b.turns.len(), 3);
    assert_eq!(
        exported_b.turns[1].tool_calls[0].output,
        Some(json!({ "text": "export interface Slide { id: string; }" }))
    );
    let usage_b = exported_b.turns[2].usage.as_ref().unwrap();
    assert_eq!(usage_b.input_tokens, Some(500));
    assert_eq!(usage_b.output_tokens, Some(175));
    assert_eq!(usage_b.cache_read_tokens, Some(4100));
    assert_eq!(usage_b.total_tokens, Some(4775));

    // Collision guard + Multi-head coexistence
    assert!(adapter
        .restore_head(
            &snap,
            &RestoreOptions {
                env: Some(env_b.clone()),
                target_project_path: Some(proj_b.path().to_path_buf()),
                ..Default::default()
            },
        )
        .await
        .is_err());

    let fork_id =
        derive_fork_conversation_uuid(HeadId::new("pc-b", HarnessId::Workbuddy, "fork-wb"))
            .to_string();
    let fork_res = adapter
        .restore_head(
            &snap,
            &RestoreOptions {
                env: Some(env_b.clone()),
                target_project_path: Some(proj_b.path().to_path_buf()),
                target_conversation_id: Some(fork_id.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(fork_res.conversation_id.as_deref(), Some(fork_id.as_str()));

    let list_b = adapter
        .list_sessions(&ListFilter {
            env: Some(env_b.clone()),
            project_path: Some(proj_b_str.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(list_b.len(), 2, "parent + fork head must coexist in WorkBuddy");

    // Handoff mode
    let handoff = adapter
        .restore_head(
            &snap,
            &RestoreOptions {
                env: Some(env_b.clone()),
                target_project_path: Some(proj_b.path().to_path_buf()),
                mode: RestoreMode::Handoff,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(handoff.mode, RestoreMode::Handoff);
    assert!(handoff
        .launch_command
        .as_deref()
        .unwrap()
        .contains("open -a \"WorkBuddy\""));
}

// ===========================================================================
// 4. WorkBuddy Family (workbuddy-ai, codebuddy)
// ===========================================================================

#[tokio::test]
async fn workbuddy_family_isolation_meta_native_restore_and_multihead() {
    let home = TempDir::new().unwrap();
    let proj = TempDir::new().unwrap();
    let proj_str = proj.path().to_string_lossy().into_owned();
    let env = AdapterEnv::with_home(home.path()).with_macos(true);

    let make_wb_lines = |sid: &str, prompt: &str| {
        [
            json!({ "type": "session-meta", "sessionId": sid, "timestamp": 1764600000000_i64 })
                .to_string(),
            json!({
                "type": "message",
                "role": "user",
                "sessionId": sid,
                "cwd": proj_str,
                "timestamp": 1764600001000_i64,
                "content": [{ "type": "input_text", "text": prompt }]
            })
            .to_string(),
            json!({
                "type": "message",
                "role": "assistant",
                "sessionId": sid,
                "cwd": proj_str,
                "timestamp": 1764600005000_i64,
                "content": [{ "type": "output_text", "text": format!("Reply: {prompt}") }],
                "providerData": { "model": "hunyuan-coder" }
            })
            .to_string(),
        ]
        .join("\n")
            + "\n"
    };

    // Seed .workbuddy-ai & .codebuddy ONLY (NOT .workbuddy!)
    let wbai_dir = home.path().join(".workbuddy-ai/projects/team/proj-a");
    fs::create_dir_all(&wbai_dir).unwrap();
    fs::write(
        wbai_dir.join("wbai-1.jsonl"),
        make_wb_lines("wbai-1", "WorkBuddy AI task"),
    )
    .unwrap();

    let cb_dir = home.path().join(".codebuddy/projects/proj-b");
    fs::create_dir_all(&cb_dir).unwrap();
    fs::write(
        cb_dir.join("cb-1.jsonl"),
        make_wb_lines("cb-1", "CodeBuddy CLI task"),
    )
    .unwrap();
    fs::write(
        cb_dir.join("cb-1.meta.json"),
        json!({ "title": "CodeBuddy Custom Title" }).to_string(),
    )
    .unwrap();

    let reg = AdapterRegistry::with_all_defaults(env.clone());
    assert!(
        !reg.get(HarnessId::Workbuddy)
            .unwrap()
            .detect(&env)
            .await
            .unwrap()
            .detected,
        "workbuddy must NOT falsely detect .workbuddy-ai"
    );
    assert!(reg
        .get(HarnessId::WorkbuddyAi)
        .unwrap()
        .detect(&env)
        .await
        .unwrap()
        .detected);
    assert!(reg
        .get(HarnessId::Codebuddy)
        .unwrap()
        .detect(&env)
        .await
        .unwrap()
        .detected);

    let exp_opts = ExportOptions {
        env: Some(env.clone()),
        ..Default::default()
    };
    let cb_exp = reg
        .get(HarnessId::Codebuddy)
        .unwrap()
        .export_session("cb-1", &exp_opts)
        .await
        .unwrap();
    assert_eq!(cb_exp.title, "CodeBuddy Custom Title");
    assert_eq!(cb_exp.turns.len(), 2);

    let wbai_exp = reg
        .get(HarnessId::WorkbuddyAi)
        .unwrap()
        .export_session("wbai-1", &exp_opts)
        .await
        .unwrap();
    assert_eq!(wbai_exp.harness, HarnessId::WorkbuddyAi);
    assert_eq!(wbai_exp.turns.len(), 2);

    // Native restore + multi-head coexistence + handoff on clean home_b for BOTH
    let home_b = TempDir::new().unwrap();
    let env_b = AdapterEnv::with_home(home_b.path()).with_macos(true);
    for (hid, exp) in [
        (HarnessId::Codebuddy, &cb_exp),
        (HarnessId::WorkbuddyAi, &wbai_exp),
    ] {
        let adapter = reg.get(hid).unwrap();
        let snap = exported_to_hydrated_snapshot(exp, "main", "mac-a");
        let r1 = adapter
            .restore_head(
                &snap,
                &RestoreOptions {
                    env: Some(env_b.clone()),
                    target_project_path: Some(proj.path().to_path_buf()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(r1.mode, RestoreMode::Native);
        assert!(r1.native_path.as_ref().unwrap().is_file());

        let fork_id =
            derive_fork_conversation_uuid(HeadId::new("pc-b", hid, "fork-1")).to_string();
        let r2 = adapter
            .restore_head(
                &snap,
                &RestoreOptions {
                    env: Some(env_b.clone()),
                    target_project_path: Some(proj.path().to_path_buf()),
                    target_conversation_id: Some(fork_id.clone()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(r2.conversation_id.as_deref(), Some(fork_id.as_str()));

        let listed_b = adapter
            .list_sessions(&ListFilter {
                env: Some(env_b.clone()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(listed_b.len(), 2);

        let ho = adapter
            .restore_head(
                &snap,
                &RestoreOptions {
                    env: Some(env_b.clone()),
                    mode: RestoreMode::Handoff,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(ho.mode, RestoreMode::Handoff);
        assert!(ho.handoff_path.as_ref().unwrap().is_file());
    }
}

// ===========================================================================
// 5. Claude Family (claude-desktop, qoder, qoder-cn)
// ===========================================================================

#[tokio::test]
async fn claude_family_negative_guard_parsing_native_restore_and_multihead() {
    let home = TempDir::new().unwrap();
    let proj = TempDir::new().unwrap();
    let proj_str = proj.path().to_string_lossy().into_owned();
    let env = AdapterEnv::with_home(home.path()).with_macos(true);

    // Negative guard: bare ~/.qoder & ~/.qoder-cn WITHOUT projects/ must NOT detect!
    fs::create_dir_all(home.path().join(".qoder")).unwrap();
    fs::create_dir_all(home.path().join(".qoder-cn")).unwrap();
    let reg = AdapterRegistry::with_all_defaults(env.clone());
    assert!(!reg
        .get(HarnessId::Qoder)
        .unwrap()
        .detect(&env)
        .await
        .unwrap()
        .detected);
    assert!(!reg
        .get(HarnessId::QoderCn)
        .unwrap()
        .detect(&env)
        .await
        .unwrap()
        .detected);
    assert!(!reg
        .get(HarnessId::ClaudeDesktop)
        .unwrap()
        .detect(&env)
        .await
        .unwrap()
        .detected);

    let sample_lines = |sid: &str, prompt: &str| {
        [
            "{malformed-line".to_string(),
            json!({
                "type": "user",
                "sessionId": sid,
                "cwd": proj_str,
                "timestamp": "2026-12-01T12:00:00.000Z",
                "message": { "role": "user", "content": prompt }
            })
            .to_string(),
            json!({
                "type": "assistant",
                "sessionId": sid,
                "cwd": proj_str,
                "timestamp": "2026-12-01T12:00:10.000Z",
                "message": {
                    "role": "assistant",
                    "model": "claude-sonnet-4-5",
                    "content": [
                        { "type": "thinking", "thinking": "Plan changes carefully." },
                        { "type": "text", "text": format!("Handled: {prompt}") }
                    ],
                    "usage": { "input_tokens": 100, "output_tokens": 40 }
                }
            })
            .to_string(),
        ]
        .join("\n")
            + "\n"
    };

    // Seed claude-desktop
    let cd_dir = home.path().join(
        "Library/Application Support/Claude/local-agent-mode-sessions/org1/user1/local_abc/.claude/projects/-proj",
    );
    fs::create_dir_all(&cd_dir).unwrap();
    fs::write(
        cd_dir.join("cd-sess-1.jsonl"),
        sample_lines("cd-sess-1", "Desktop agent task"),
    )
    .unwrap();

    // Seed qoder + sidechain agent file
    let qoder_proj = home.path().join(".qoder/projects/-proj");
    fs::create_dir_all(&qoder_proj).unwrap();
    fs::write(
        qoder_proj.join("qoder-sess-1.jsonl"),
        sample_lines("qoder-sess-1", "Qoder global refactor"),
    )
    .unwrap();
    fs::write(
        qoder_proj.join("agent-sidechain.jsonl"),
        sample_lines("agent-sidechain", "Subagent task"),
    )
    .unwrap();

    // Seed qoder-cn
    let qodercn_proj = home.path().join(".qoder-cn/projects/-proj");
    fs::create_dir_all(&qodercn_proj).unwrap();
    fs::write(
        qodercn_proj.join("qodercn-sess-1.jsonl"),
        sample_lines("qodercn-sess-1", "Qoder CN lint fix"),
    )
    .unwrap();

    let exp_opts = ExportOptions {
        env: Some(env.clone()),
        ..Default::default()
    };
    for (hid, expected_id) in [
        (HarnessId::ClaudeDesktop, "cd-sess-1"),
        (HarnessId::Qoder, "qoder-sess-1"),
        (HarnessId::QoderCn, "qodercn-sess-1"),
    ] {
        let adapter = reg.get(hid).unwrap();
        assert!(adapter.detect(&env).await.unwrap().detected);
        let list = adapter
            .list_sessions(&ListFilter {
                env: Some(env.clone()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(list.len(), 1, "sidechain must be filtered for {hid}");
        assert_eq!(list[0].conversation_id, expected_id);

        let exp = adapter.export_session(expected_id, &exp_opts).await.unwrap();
        assert_eq!(exp.harness, hid);
        assert_eq!(exp.turns.len(), 2);
        assert_eq!(exp.turns[1].thinking.as_deref(), Some("Plan changes carefully."));
    }

    // Native restore + multi-head coexistence for qoder & qoder-cn; handoff for claude-desktop
    let home_b = TempDir::new().unwrap();
    let env_b = AdapterEnv::with_home(home_b.path()).with_macos(true);

    let cd_snap = make_minimal_snapshot(HarnessId::ClaudeDesktop, "cd-sess-1", "Claude Desktop");
    let cd_res = reg
        .get(HarnessId::ClaudeDesktop)
        .unwrap()
        .restore_head(
            &cd_snap,
            &RestoreOptions {
                env: Some(env_b.clone()),
                target_project_path: Some(proj.path().to_path_buf()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(cd_res.mode, RestoreMode::Handoff);
    assert!(cd_res.handoff_path.as_ref().unwrap().is_file());

    for hid in [HarnessId::Qoder, HarnessId::QoderCn] {
        let adapter = reg.get(hid).unwrap();
        let snap = make_minimal_snapshot(hid, "550e8400-e29b-41d4-a716-446655440123", "Qoder Task");
        let r1 = adapter
            .restore_head(
                &snap,
                &RestoreOptions {
                    env: Some(env_b.clone()),
                    target_project_path: Some(proj.path().to_path_buf()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(r1.mode, RestoreMode::Native);
        assert!(r1.native_path.as_ref().unwrap().is_file());

        // Collision guard without force
        assert!(adapter
            .restore_head(
                &snap,
                &RestoreOptions {
                    env: Some(env_b.clone()),
                    target_project_path: Some(proj.path().to_path_buf()),
                    ..Default::default()
                },
            )
            .await
            .is_err());

        // Multi-head coexistence via target_conversation_id
        let fork_id = derive_fork_conversation_uuid(HeadId::new("pc-b", hid, "fork-q")).to_string();
        let r2 = adapter
            .restore_head(
                &snap,
                &RestoreOptions {
                    env: Some(env_b.clone()),
                    target_project_path: Some(proj.path().to_path_buf()),
                    target_conversation_id: Some(fork_id.clone()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(r2.conversation_id.as_deref(), Some(fork_id.as_str()));

        let listed = adapter
            .list_sessions(&ListFilter {
                env: Some(env_b.clone()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(listed.len(), 2);
    }
}

// ===========================================================================
// 6. Pi Family (omp, stepcode, raft, cindy) + Smallstep `step` Collision Guard
// ===========================================================================

#[tokio::test]
async fn pi_family_step_binary_guard_parsing_native_restore_and_multihead() {
    let home = TempDir::new().unwrap();
    let xdg_data = TempDir::new().unwrap();
    let proj = TempDir::new().unwrap();
    let bin_dir = TempDir::new().unwrap();
    let proj_str = proj.path().to_string_lossy().into_owned();

    // Critical guard: `step` binary on PATH MUST NOT trigger StepCode!
    make_fake_executable(bin_dir.path(), "step");
    let env_step_guard = AdapterEnv::with_home(home.path())
        .with_macos(true)
        .with_env("PATH", bin_dir.path().to_string_lossy().into_owned())
        .with_env(
            "XDG_DATA_HOME",
            xdg_data.path().to_string_lossy().into_owned(),
        );
    let reg_guard = AdapterRegistry::with_all_defaults(env_step_guard.clone());
    assert!(
        !reg_guard
            .get(HarnessId::Stepcode)
            .unwrap()
            .detect(&env_step_guard)
            .await
            .unwrap()
            .detected,
        "StepCode must NOT trigger on Smallstep `step` binary!"
    );

    let sample_pi = |id: &str, title: &str, prompt: &str| {
        [
            json!({
                "type": "session",
                "version": 3,
                "id": id,
                "timestamp": "2026-12-01T14:00:00.000Z",
                "cwd": proj_str
            })
            .to_string(),
            json!({
                "type": "session_info",
                "id": "n0",
                "parentId": null,
                "timestamp": "2026-12-01T14:00:01.000Z",
                "name": title
            })
            .to_string(),
            json!({
                "type": "message",
                "id": "n1",
                "parentId": "n0",
                "timestamp": "2026-12-01T14:00:02.000Z",
                "message": { "role": "user", "content": [{ "type": "text", "text": prompt }] }
            })
            .to_string(),
            json!({
                "type": "message",
                "id": "n2",
                "parentId": "n1",
                "timestamp": "2026-12-01T14:00:05.000Z",
                "message": {
                    "role": "assistant",
                    "provider": "anthropic",
                    "model": "claude-sonnet-4-5",
                    "content": [{ "type": "text", "text": format!("Done: {prompt}") }]
                }
            })
            .to_string(),
        ]
        .join("\n")
            + "\n"
    };

    // Seed omp (profile + XDG)
    let omp_prof = home.path().join(".omp/profiles/work/agent/sessions/--proj--");
    fs::create_dir_all(&omp_prof).unwrap();
    fs::write(
        omp_prof.join("2026-12-01T14-00-00Z_omp-sess-1.jsonl"),
        sample_pi("omp-sess-1", "OMP Profile Session", "Refactor cache"),
    )
    .unwrap();
    let omp_xdg = xdg_data.path().join("omp/sessions");
    fs::create_dir_all(&omp_xdg).unwrap();
    fs::write(
        omp_xdg.join("2026-12-02T14-00-00Z_omp-sess-2.jsonl"),
        sample_pi("omp-sess-2", "OMP XDG Session", "Audit metrics"),
    )
    .unwrap();

    // Seed stepcode
    let step_sess = home.path().join(".stepcode/agent/sessions/--proj--");
    fs::create_dir_all(&step_sess).unwrap();
    fs::write(
        step_sess.join("2026-12-01_step-sess-1.jsonl"),
        sample_pi("step-sess-1", "StepCode Task", "Implement parser"),
    )
    .unwrap();

    // Seed raft
    let raft_sess = home.path().join(".slock/agents/coder-1/.pi-sessions");
    fs::create_dir_all(&raft_sess).unwrap();
    fs::write(
        raft_sess.join("2026-12-01_raft-sess-1.jsonl"),
        sample_pi("raft-sess-1", "Raft Agent Run", "Review PR"),
    )
    .unwrap();

    // Seed cindy
    let cindy_sess = home
        .path()
        .join("Library/Application Support/Cindy/pi-agent-home/sessions");
    fs::create_dir_all(&cindy_sess).unwrap();
    fs::write(
        cindy_sess.join("2026-12-01_cindy-sess-1.jsonl"),
        sample_pi("cindy-sess-1", "Cindy Chat", "Draft changelog"),
    )
    .unwrap();

    let env = AdapterEnv::with_home(home.path())
        .with_macos(true)
        .with_env(
            "XDG_DATA_HOME",
            xdg_data.path().to_string_lossy().into_owned(),
        );
    let reg = AdapterRegistry::with_all_defaults(env.clone());
    let exp_opts = ExportOptions {
        env: Some(env.clone()),
        ..Default::default()
    };

    assert!(reg.get(HarnessId::Omp).unwrap().detect(&env).await.unwrap().detected);
    assert_eq!(
        reg.get(HarnessId::Omp)
            .unwrap()
            .list_sessions(&ListFilter {
                env: Some(env.clone()),
                ..Default::default()
            })
            .await
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        reg.get(HarnessId::Omp)
            .unwrap()
            .export_session("omp-sess-1", &exp_opts)
            .await
            .unwrap()
            .title,
        "OMP Profile Session"
    );

    for (hid, sid, expected_title) in [
        (HarnessId::Stepcode, "step-sess-1", "StepCode Task"),
        (HarnessId::Raft, "raft-sess-1", "Raft Agent Run"),
        (HarnessId::Cindy, "cindy-sess-1", "Cindy Chat"),
    ] {
        let adapter = reg.get(hid).unwrap();
        assert!(adapter.detect(&env).await.unwrap().detected);
        let list = adapter
            .list_sessions(&ListFilter {
                env: Some(env.clone()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(list.len(), 1);
        let exp = adapter.export_session(sid, &exp_opts).await.unwrap();
        assert_eq!(exp.harness, hid);
        assert_eq!(exp.title, expected_title);
        assert_eq!(exp.turns.len(), 2);
    }

    // Native restore + multi-head coexistence for omp & stepcode; handoff for raft & cindy
    let home_b = TempDir::new().unwrap();
    let env_b = AdapterEnv::with_home(home_b.path()).with_macos(true);

    for hid in [HarnessId::Omp, HarnessId::Stepcode] {
        let adapter = reg.get(hid).unwrap();
        let snap = make_minimal_snapshot(hid, "550e8400-e29b-41d4-a716-446655440456", "Pi Family");
        let r1 = adapter
            .restore_head(
                &snap,
                &RestoreOptions {
                    env: Some(env_b.clone()),
                    target_project_path: Some(proj.path().to_path_buf()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(r1.mode, RestoreMode::Native);
        assert!(r1.native_path.as_ref().unwrap().is_file());

        let fork_id = derive_fork_conversation_uuid(HeadId::new("pc-b", hid, "fork-p")).to_string();
        let r2 = adapter
            .restore_head(
                &snap,
                &RestoreOptions {
                    env: Some(env_b.clone()),
                    target_project_path: Some(proj.path().to_path_buf()),
                    target_conversation_id: Some(fork_id.clone()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(r2.conversation_id.as_deref(), Some(fork_id.as_str()));

        let listed = adapter
            .list_sessions(&ListFilter {
                env: Some(env_b.clone()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(listed.len(), 2);
    }

    for hid in [HarnessId::Raft, HarnessId::Cindy] {
        let snap = make_minimal_snapshot(hid, "handoff-id", "Pi Handoff");
        let r = reg
            .get(hid)
            .unwrap()
            .restore_head(
                &snap,
                &RestoreOptions {
                    env: Some(env_b.clone()),
                    target_project_path: Some(proj.path().to_path_buf()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(r.mode, RestoreMode::Handoff);
        assert!(r.handoff_path.as_ref().unwrap().is_file());
    }
}

// ===========================================================================
// 7. Mainstream Tier 2 (7): Cline, Droid, Grok, DSH (+ zstd!), Hermes, Devin, MiniMax Code
// ===========================================================================

#[tokio::test]
async fn mainstream_tier2_adapters_parse_zstd_wal_dedup_and_handoff() {
    let home = TempDir::new().unwrap();
    let xdg_data = TempDir::new().unwrap();
    let proj = TempDir::new().unwrap();
    let proj_str = proj.path().to_string_lossy().into_owned();

    // 1. Cline
    let cline_sess = home.path().join(".cline/data/sessions/cline-1");
    fs::create_dir_all(&cline_sess).unwrap();
    fs::write(
        cline_sess.join("cline-1.json"),
        json!({ "id": "cline-1", "title": "Cline Migration", "cwd": proj_str, "createdAt": "2026-12-01T10:00:00.000Z" }).to_string(),
    )
    .unwrap();
    fs::write(
        cline_sess.join("cline-1.messages.json"),
        json!([
            { "role": "user", "content": [{ "type": "text", "text": "Migrate auth middleware" }] },
            {
                "role": "assistant",
                "model": "claude-sonnet-4",
                "content": [
                    { "type": "thinking", "thinking": "Check token expiry claims." },
                    { "type": "tool_use", "id": "tc-cline", "name": "read_file", "input": { "path": "auth.rs" } },
                    { "type": "text", "text": "Migrated cleanly." }
                ]
            }
        ])
        .to_string(),
    )
    .unwrap();

    // 2. Droid
    let droid_dir = home.path().join(".factory/sessions/proj-a");
    fs::create_dir_all(&droid_dir).unwrap();
    fs::write(
        droid_dir.join("droid-1.settings.json"),
        json!({ "model": "claude-opus-4", "sessionTitle": "Droid Perf Audit", "cwd": proj_str })
            .to_string(),
    )
    .unwrap();
    fs::write(
        droid_dir.join("droid-1.jsonl"),
        [
            json!({ "type": "session_start", "id": "droid-1", "cwd": proj_str }).to_string(),
            "{bad-json-line".to_string(),
            json!({ "type": "message", "message": { "role": "user", "content": "Profile hot loop" } }).to_string(),
            json!({ "type": "message", "message": { "role": "assistant", "content": [{ "type": "text", "text": "Reduced allocations by 60%." }] } }).to_string(),
        ]
        .join("\n")
            + "\n",
    )
    .unwrap();

    // 3. Grok Build (URL-encoded CWD + summary.json + chat_history.jsonl)
    let grok_dir = home
        .path()
        .join(".grok/sessions")
        .join(percent_encode_uri_component(&proj_str))
        .join("grok-1");
    fs::create_dir_all(&grok_dir).unwrap();
    fs::write(
        grok_dir.join("summary.json"),
        json!({ "id": "grok-1", "title": "Grok Build Session", "model": "grok-code-fast" })
            .to_string(),
    )
    .unwrap();
    fs::write(
        grok_dir.join("chat_history.jsonl"),
        [
            json!({ "role": "user", "content": "Write benchmark harness" }).to_string(),
            json!({ "role": "assistant", "content": "Benchmark ready." }).to_string(),
        ]
        .join("\n")
            + "\n",
    )
    .unwrap();

    // 4. DeepSeek Harness (plain .jsonl + native pure-Rust .jsonl.zst + corrupt .jsonl.zst)
    let dsh_dir = home.path().join(".dsh/sessions/proj-a/dsh-1");
    fs::create_dir_all(&dsh_dir).unwrap();
    fs::write(
        dsh_dir.join("session.v1.jsonl"),
        [
            json!({ "type": "session", "id": "dsh-1", "cwd": proj_str, "title": "DSH Reasoner Task" }).to_string(),
            json!({ "role": "user", "content": "Prove invariant", "timestamp": "2026-12-01T15:00:00.000Z" }).to_string(),
            json!({
                "role": "assistant",
                "model": "deepseek-reasoner",
                "reasoning_content": "Step-by-step induction.",
                "content": "Invariant holds.",
                "timestamp": "2026-12-01T15:00:10.000Z"
            })
            .to_string(),
        ]
        .join("\n")
            + "\n",
    )
    .unwrap();

    let dsh_zst_dir = home.path().join(".dsh/sessions/proj-a/dsh-zst");
    fs::create_dir_all(&dsh_zst_dir).unwrap();
    let zst_payload = [
        json!({ "type": "session", "id": "dsh-zst", "cwd": proj_str, "title": "Compressed DSH Session" }).to_string(),
        json!({ "role": "user", "content": "Decompress zstd stream" }).to_string(),
        json!({ "role": "assistant", "content": "Decompressed cleanly in pure Rust!" }).to_string(),
    ]
    .join("\n")
        + "\n";
    // Extract standard raw Zstd frame body after the 11-byte HCHK1 header
    let hchk1_frame = huma_core::cas::encode_hchk1(zst_payload.as_bytes(), 3).unwrap();
    let raw_zstd = &hchk1_frame[11..];
    assert_eq!(&raw_zstd[0..4], &[0x28, 0xB5, 0x2F, 0xFD]);
    fs::write(dsh_zst_dir.join("session.v2.jsonl.zst"), raw_zstd).unwrap();
    let dsh_bad_dir = home.path().join(".dsh/sessions/proj-a/dsh-corrupt");
    fs::create_dir_all(&dsh_bad_dir).unwrap();
    fs::write(dsh_bad_dir.join("session.bad.jsonl.zst"), b"not-zstd").unwrap();

    // 5. Hermes Agent (WAL-mode main + profile state.db)
    fs::create_dir_all(home.path().join(".hermes/profiles/research")).unwrap();
    {
        let conn = Connection::open(home.path().join(".hermes/state.db")).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE sessions (id TEXT PRIMARY KEY, title TEXT, cwd TEXT, model TEXT, started_at INTEGER, ended_at INTEGER);
             CREATE TABLE messages (id INTEGER PRIMARY KEY, session_id TEXT, role TEXT, content TEXT, reasoning TEXT, tool_calls TEXT, timestamp INTEGER);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO sessions VALUES ('hermes-1', 'Hermes Main', ?1, 'claude-4', 1764600000, 1764600060)",
            [&proj_str],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages (session_id, role, content, timestamp) VALUES ('hermes-1', 'user', 'Analyze logs', 1764600005)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages (session_id, role, content, reasoning, tool_calls, timestamp) VALUES ('hermes-1', 'assistant', 'Found 2 anomalies.', 'Checked stderr spikes.', ?1, 1764600010)",
            [json!([{ "id": "hc1", "name": "grep_logs", "arguments": { "q": "ERR" } }]).to_string()],
        )
        .unwrap();
    }
    {
        let conn =
            Connection::open(home.path().join(".hermes/profiles/research/state.db")).unwrap();
        conn.execute_batch(
            "CREATE TABLE sessions (id TEXT PRIMARY KEY, title TEXT, started_at INTEGER);
             CREATE TABLE messages (id INTEGER PRIMARY KEY, session_id TEXT, role TEXT, content TEXT, timestamp INTEGER);
             INSERT INTO sessions VALUES ('p-1', 'Hermes Research', 1764600100);
             INSERT INTO messages (session_id, role, content, timestamp) VALUES ('p-1', 'user', 'Compare papers', 1764600105);",
        )
        .unwrap();
    }

    // 6. Devin (WAL SQLite sessions.db + log.jsonl)
    let devin_root = xdg_data.path().join("devin/cli");
    fs::create_dir_all(devin_root.join("sessions/devin-log-1")).unwrap();
    {
        let conn = Connection::open(devin_root.join("sessions.db")).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE sessions (id TEXT PRIMARY KEY, title TEXT, cwd TEXT, created_at INTEGER, updated_at INTEGER);
             CREATE TABLE message_nodes (id TEXT PRIMARY KEY, session_id TEXT, role TEXT, content TEXT, created_at INTEGER);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO sessions VALUES ('devin-db-1', 'Devin DB Session', ?1, 1764600000, 1764600020)",
            [&proj_str],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message_nodes VALUES ('dn1', 'devin-db-1', 'user', 'Deploy worker', 1764600005)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message_nodes VALUES ('dn2', 'devin-db-1', 'assistant', 'Worker live.', 1764600015)",
            [],
        )
        .unwrap();
    }
    fs::write(
        devin_root.join("sessions/devin-log-1/log.jsonl"),
        format!(
            "{}\n",
            json!({ "role": "user", "content": "Check CI failure", "cwd": proj_str })
        ),
    )
    .unwrap();

    // 7. MiniMax Code
    let mm_dir = home
        .path()
        .join(".minimax/v2/sessions/2026/12/03/abc-session_001");
    fs::create_dir_all(&mm_dir).unwrap();
    fs::write(
        mm_dir.join("messages_001.jsonl"),
        [
            json!({ "role": "user", "cwd": proj_str, "content": "Optimize bundle size" }).to_string(),
            json!({ "role": "assistant", "model": "MiniMax-M2", "content": "Tree-shook unused modules." }).to_string(),
        ]
        .join("\n")
            + "\n",
    )
    .unwrap();

    let env = AdapterEnv::with_home(home.path())
        .with_macos(true)
        .with_env(
            "XDG_DATA_HOME",
            xdg_data.path().to_string_lossy().into_owned(),
        );
    let reg = AdapterRegistry::with_all_defaults(env.clone());
    let exp_opts = ExportOptions {
        env: Some(env.clone()),
        ..Default::default()
    };

    // Cline
    let cline_exp = reg
        .get(HarnessId::Cline)
        .unwrap()
        .export_session("cline-1", &exp_opts)
        .await
        .unwrap();
    assert_eq!(cline_exp.title, "Cline Migration");
    assert_eq!(cline_exp.turns.len(), 2);
    assert_eq!(cline_exp.turns[1].tool_calls[0].name, "read_file");

    // Droid
    let droid_exp = reg
        .get(HarnessId::Droid)
        .unwrap()
        .export_session("droid-1", &exp_opts)
        .await
        .unwrap();
    assert_eq!(droid_exp.title, "Droid Perf Audit");
    assert_eq!(droid_exp.turns.len(), 2);

    // Grok
    let grok_exp = reg
        .get(HarnessId::Grok)
        .unwrap()
        .export_session("grok-1", &exp_opts)
        .await
        .unwrap();
    assert_eq!(grok_exp.project_path.as_deref(), Some(proj_str.as_str()));
    assert_eq!(grok_exp.turns.len(), 2);

    // DSH (both plain & zstd!)
    let dsh_list = reg
        .get(HarnessId::Dsh)
        .unwrap()
        .list_sessions(&ListFilter {
            env: Some(env.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(dsh_list.len(), 2);
    let dsh_exp = reg
        .get(HarnessId::Dsh)
        .unwrap()
        .export_session("dsh-1", &exp_opts)
        .await
        .unwrap();
    assert_eq!(
        dsh_exp.turns[1].thinking.as_deref(),
        Some("Step-by-step induction.")
    );
    let dsh_zst_exp = reg
        .get(HarnessId::Dsh)
        .unwrap()
        .export_session("dsh-zst", &exp_opts)
        .await
        .unwrap();
    assert_eq!(dsh_zst_exp.title, "Compressed DSH Session");
    assert_eq!(dsh_zst_exp.turns.len(), 2);

    // Hermes
    assert_eq!(
        reg.get(HarnessId::Hermes)
            .unwrap()
            .list_sessions(&ListFilter {
                env: Some(env.clone()),
                ..Default::default()
            })
            .await
            .unwrap()
            .len(),
        2
    );
    let hermes_main = reg
        .get(HarnessId::Hermes)
        .unwrap()
        .export_session("hermes-1", &exp_opts)
        .await
        .unwrap();
    assert_eq!(
        hermes_main.turns[1].thinking.as_deref(),
        Some("Checked stderr spikes.")
    );
    assert_eq!(hermes_main.turns[1].tool_calls[0].name, "grep_logs");
    let hermes_prof = reg
        .get(HarnessId::Hermes)
        .unwrap()
        .export_session("research:p-1", &exp_opts)
        .await
        .unwrap();
    assert_eq!(hermes_prof.title, "Hermes Research");

    // Devin
    let devin_ids: BTreeSet<String> = reg
        .get(HarnessId::Devin)
        .unwrap()
        .list_sessions(&ListFilter {
            env: Some(env.clone()),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_iter()
        .map(|s| s.conversation_id)
        .collect();
    assert_eq!(
        devin_ids,
        BTreeSet::from(["devin-db-1".to_string(), "devin-log-1".to_string()])
    );

    // MiniMax Code
    let mm_exp = reg
        .get(HarnessId::MinimaxCode)
        .unwrap()
        .export_session("abc-session_001", &exp_opts)
        .await
        .unwrap();
    assert_eq!(mm_exp.turns.len(), 2);

    // RestoreMode::Handoff verification across all 7 mainstream Tier 2 adapters
    for hid in [
        HarnessId::Cline,
        HarnessId::Droid,
        HarnessId::Grok,
        HarnessId::Dsh,
        HarnessId::Hermes,
        HarnessId::Devin,
        HarnessId::MinimaxCode,
    ] {
        let snap = make_minimal_snapshot(hid, "h-1", "Mainstream Handoff");
        let res = reg
            .get(hid)
            .unwrap()
            .restore_head(
                &snap,
                &RestoreOptions {
                    env: Some(env.clone()),
                    target_project_path: Some(proj.path().to_path_buf()),
                    target_conversation_id: Some("custom-fork-id".to_string()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(res.mode, RestoreMode::Handoff);
        assert_eq!(res.conversation_id.as_deref(), Some("custom-fork-id"));
        assert!(res.handoff_path.as_ref().unwrap().is_file());
    }
}

// ===========================================================================
// 8. Secondary Apps (5): Dim, LiveAgent, Alma, OpenMausBot, CatPaw
//    + CatPaw Negative Guard + Corrupt SQLite Safety
// ===========================================================================

#[tokio::test]
async fn secondary_apps_all_five_schemas_negative_guard_and_corrupt_sqlite_safety() {
    let home = TempDir::new().unwrap();
    let proj = TempDir::new().unwrap();
    let proj_str = proj.path().to_string_lossy().into_owned();
    let env = AdapterEnv::with_home(home.path()).with_macos(true);

    // Negative guard: empty ~/.sankuai must NOT trigger catpaw
    fs::create_dir_all(home.path().join(".sankuai")).unwrap();
    let reg = AdapterRegistry::with_all_defaults(env.clone());
    assert!(!reg
        .get(HarnessId::Catpaw)
        .unwrap()
        .detect(&env)
        .await
        .unwrap()
        .detected);

    // 1. Dim
    fs::create_dir_all(home.path().join(".dimcode-alpha/rust")).unwrap();
    {
        let conn = Connection::open(home.path().join(".dimcode-alpha/rust/dimcode.sqlite")).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE agent_sessions (id TEXT PRIMARY KEY, title TEXT, cwd TEXT, created_at INTEGER, updated_at INTEGER);
             CREATE TABLE agent_messages (id INTEGER PRIMARY KEY, session_id TEXT, role TEXT, content TEXT, created_at INTEGER);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO agent_sessions VALUES ('dim-1', 'Dim Rust Audit', ?1, 1764600000, 1764600010)",
            [&proj_str],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO agent_messages (session_id, role, content, created_at) VALUES ('dim-1', 'user', 'Check lifetimes', 1764600002)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO agent_messages (session_id, role, content, created_at) VALUES ('dim-1', 'assistant', 'Lifetimes look sound.', 1764600008)",
            [],
        )
        .unwrap();
    }

    // 2. LiveAgent
    let live_dir = home.path().join(".liveagent/sessions/proj-x/live-1");
    fs::create_dir_all(&live_dir).unwrap();
    fs::write(
        live_dir.join("session.jsonl"),
        [
            json!({ "type": "session", "id": "live-1", "cwd": proj_str, "title": "LiveAgent Debugging" }).to_string(),
            "{truncated".to_string(),
            json!({ "role": "user", "content": "Inspect websocket reconnect" }).to_string(),
            json!({ "role": "assistant", "content": "Added exponential backoff." }).to_string(),
        ]
        .join("\n")
            + "\n",
    )
    .unwrap();

    // 3. Alma
    let alma_dir = home.path().join("Library/Application Support/alma");
    fs::create_dir_all(&alma_dir).unwrap();
    {
        let conn = Connection::open(alma_dir.join("chat_threads.db")).unwrap();
        conn.execute_batch(
            "CREATE TABLE chat_threads (id TEXT PRIMARY KEY, title TEXT, created_at INTEGER, updated_at INTEGER);
             CREATE TABLE messages (id TEXT PRIMARY KEY, thread_id TEXT, role TEXT, content TEXT, created_at INTEGER);
             INSERT INTO chat_threads VALUES ('alma-1', 'Alma Architecture', 1764600000, 1764600015);
             INSERT INTO messages VALUES ('am1', 'alma-1', 'user', 'Outline storage layers', 1764600005);
             INSERT INTO messages VALUES ('am2', 'alma-1', 'assistant', 'Three layers proposed.', 1764600010);",
        )
        .unwrap();
    }

    // 4. OpenMausBot (flat messages grouped by chat_id + inbound/outbound direction mapping)
    fs::create_dir_all(home.path().join(".openmausbot")).unwrap();
    {
        let conn = Connection::open(home.path().join(".openmausbot/messages.db")).unwrap();
        conn.execute_batch(
            "CREATE TABLE messages (id INTEGER PRIMARY KEY, chat_id TEXT, direction TEXT, text TEXT, timestamp INTEGER);
             INSERT INTO messages (chat_id, direction, text, timestamp) VALUES ('chat-42', 'inbound', 'Summarize PR #12', 1764600001);
             INSERT INTO messages (chat_id, direction, text, timestamp) VALUES ('chat-42', 'outbound', 'PR #12 updates sync.', 1764600006);",
        )
        .unwrap();
    }

    // 5. CatPaw (t_conversations with embedded JSON messages column)
    let catpaw_dir = home.path().join(".sankuai/CatPawAI/sqliteDB");
    fs::create_dir_all(&catpaw_dir).unwrap();
    {
        let conn = Connection::open(catpaw_dir.join("globalCache.sqlite")).unwrap();
        conn.execute_batch(
            "CREATE TABLE t_conversations (id TEXT PRIMARY KEY, title TEXT, messages TEXT, created_at INTEGER, updated_at INTEGER);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO t_conversations VALUES ('cp-1', 'CatPaw Codegen', ?1, 1764600000, 1764600020)",
            [json!([
                { "role": "user", "content": "Generate SQLite index" },
                { "role": "assistant", "content": "CREATE INDEX idx_ts ON events(ts);" }
            ])
            .to_string()],
        )
        .unwrap();
    }

    let exp_opts = ExportOptions {
        env: Some(env.clone()),
        ..Default::default()
    };
    for (hid, expected_id) in [
        (HarnessId::Dim, "dim-1"),
        (HarnessId::Liveagent, "live-1"),
        (HarnessId::Alma, "alma-1"),
        (HarnessId::Openmausbot, "chat-42"),
        (HarnessId::Catpaw, "cp-1"),
    ] {
        let adapter = reg.get(hid).unwrap();
        assert!(adapter.detect(&env).await.unwrap().detected);
        let list = adapter
            .list_sessions(&ListFilter {
                env: Some(env.clone()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].conversation_id, expected_id);
        let exp = adapter.export_session(expected_id, &exp_opts).await.unwrap();
        assert_eq!(exp.harness, hid);
        assert_eq!(exp.turns.len(), 2);

        let snap = exported_to_hydrated_snapshot(&exp, "main", "mac-a");
        let ho = adapter
            .restore_head(
                &snap,
                &RestoreOptions {
                    env: Some(env.clone()),
                    target_project_path: Some(proj.path().to_path_buf()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(ho.mode, RestoreMode::Handoff);
        assert!(ho.handoff_path.as_ref().unwrap().is_file());
    }

    // Corrupt SQLite safety across all SQLite-backed Tier 2 adapters
    let corrupt_home = TempDir::new().unwrap();
    let corrupt_env = AdapterEnv::with_home(corrupt_home.path()).with_macos(true);
    let corrupt_files = [
        ".zcode/cli/db/db.sqlite",
        ".workbuddy/workbuddy.db",
        ".hermes/state.db",
        ".local/share/devin/cli/sessions.db",
        ".dimcode-alpha/rust/dimcode.sqlite",
        "Library/Application Support/alma/chat_threads.db",
        ".openmausbot/messages.db",
        ".sankuai/CatPawAI/sqliteDB/globalCache.sqlite",
        ".t3/userdata/statev2.sqlite",
        ".t3/userdata/state.sqlite",
    ];
    for rel in corrupt_files {
        let p = corrupt_home.path().join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, b"NOT_A_VALID_SQLITE_DB_CORRUPT").unwrap();
    }
    let corrupt_reg = AdapterRegistry::with_all_defaults(corrupt_env.clone());
    for hid in [
        HarnessId::Zcode,
        HarnessId::Workbuddy,
        HarnessId::Hermes,
        HarnessId::Devin,
        HarnessId::Dim,
        HarnessId::Alma,
        HarnessId::Openmausbot,
        HarnessId::Catpaw,
        HarnessId::T3code,
    ] {
        let list = corrupt_reg
            .get(hid)
            .unwrap()
            .list_sessions(&ListFilter {
                env: Some(corrupt_env.clone()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(
            list.is_empty(),
            "corrupt SQLite for {hid} must return empty list without crashing"
        );
    }
}

// ===========================================================================
// 9. Hermetic Binary & macOS .app Bundle Detection Across Tier 2
// ===========================================================================

#[tokio::test]
async fn hermetic_binary_and_macos_app_bundle_detection_across_tier2() {
    let home = TempDir::new().unwrap();
    let bin_dir = TempDir::new().unwrap();
    let apps_dir = TempDir::new().unwrap();

    for bin in [
        "qodercli",
        "qoderclicn",
        "omp",
        "codebuddy",
        "cline",
        "droid",
        "dsh",
        "hermes",
        "devin",
        "mcode",
        "dima",
        "t3",
    ] {
        make_fake_executable(bin_dir.path(), bin);
    }

    for app in [
        "Claude.app",
        "WorkBuddy AI.app",
        "CodeBuddy.app",
        "DeepSeek Harness.app",
        "MiniMax Code.app",
        "LiveAgent.app",
        "OpenMausBot.app",
        "Alma.app",
        "Qoder.app",
        "Qoder CN.app",
        "Cindy.app",
        "T3 Code (Beta).app",
    ] {
        fs::create_dir_all(apps_dir.path().join(app)).unwrap();
    }

    let env_bins = AdapterEnv::with_home(home.path())
        .with_macos(true)
        .with_env("PATH", bin_dir.path().to_string_lossy().into_owned())
        .with_applications_dirs(Vec::new());
    let reg_bins = AdapterRegistry::with_all_defaults(env_bins.clone());

    for hid in [
        HarnessId::Qoder,
        HarnessId::QoderCn,
        HarnessId::Omp,
        HarnessId::Codebuddy,
        HarnessId::Cline,
        HarnessId::Droid,
        HarnessId::Dsh,
        HarnessId::Hermes,
        HarnessId::Devin,
        HarnessId::MinimaxCode,
        HarnessId::Dim,
        HarnessId::T3code,
    ] {
        assert!(
            reg_bins
                .get(hid)
                .unwrap()
                .detect(&env_bins)
                .await
                .unwrap()
                .detected,
            "expected binary detection for {hid}"
        );
    }
    for hid in [HarnessId::Stepcode, HarnessId::Grok, HarnessId::Catpaw] {
        assert!(
            !reg_bins
                .get(hid)
                .unwrap()
                .detect(&env_bins)
                .await
                .unwrap()
                .detected,
            "{hid} must NOT trigger on unrelated binaries"
        );
    }

    let env_apps = AdapterEnv::with_home(home.path())
        .with_macos(true)
        .with_applications_dirs(vec![apps_dir.path().to_path_buf()]);
    let reg_apps = AdapterRegistry::with_all_defaults(env_apps.clone());

    for hid in [
        HarnessId::ClaudeDesktop,
        HarnessId::WorkbuddyAi,
        HarnessId::Codebuddy,
        HarnessId::Dsh,
        HarnessId::MinimaxCode,
        HarnessId::Liveagent,
        HarnessId::Openmausbot,
        HarnessId::Alma,
        HarnessId::Qoder,
        HarnessId::QoderCn,
        HarnessId::Cindy,
        HarnessId::T3code,
    ] {
        assert!(
            reg_apps
                .get(hid)
                .unwrap()
                .detect(&env_apps)
                .await
                .unwrap()
                .detected,
            "expected macOS .app detection for {hid}"
        );
    }
}

// ===========================================================================
// 10. macOS TCC Zero-Syscall Protection Across ALL 24 Tier 2 Adapters
//     (~/Documents, ~/Desktop, ~/Downloads, ~/Library/Mobile Documents)
// ===========================================================================

#[tokio::test]
async fn macos_tcc_zero_syscall_protection_enforced_across_all_24_tier2_adapters() {
    let fake_home = TempDir::new().unwrap();
    let home = fake_home.path();
    let base_env = AdapterEnv::with_home(home).with_macos(true);

    let tcc_roots = [
        home.join("Documents"),
        home.join("Desktop"),
        home.join("Downloads"),
        home.join("Library").join("Mobile Documents"),
    ];

    // Helper returning a freshly constructed adapter pointed directly into a TCC-protected path
    let make_tcc_adapter = |hid: HarnessId, tcc_dir: PathBuf| -> Box<dyn HarnessAdapter> {
        match hid {
            HarnessId::Zcode => Box::new(ZcodeAdapter::with_dir(tcc_dir)),
            HarnessId::Workbuddy => Box::new(WorkBuddyAdapter::with_dir(tcc_dir)),
            HarnessId::WorkbuddyAi => {
                Box::new(WorkBuddyFamilyAdapter::workbuddy_ai().with_dir(tcc_dir))
            }
            HarnessId::Codebuddy => {
                Box::new(WorkBuddyFamilyAdapter::codebuddy().with_dir(tcc_dir))
            }
            HarnessId::ClaudeDesktop => {
                Box::new(ClaudeFamilyAdapter::claude_desktop().with_dir(tcc_dir))
            }
            HarnessId::Qoder => Box::new(ClaudeFamilyAdapter::qoder().with_dir(tcc_dir)),
            HarnessId::QoderCn => Box::new(ClaudeFamilyAdapter::qoder_cn().with_dir(tcc_dir)),
            HarnessId::Omp => Box::new(PiFamilyAdapter::omp().with_dir(tcc_dir)),
            HarnessId::Stepcode => Box::new(PiFamilyAdapter::stepcode().with_dir(tcc_dir)),
            HarnessId::Raft => Box::new(PiFamilyAdapter::raft().with_dir(tcc_dir)),
            HarnessId::Cindy => Box::new(PiFamilyAdapter::cindy().with_dir(tcc_dir)),
            HarnessId::Cline => Box::new(ClineAdapter::with_dir(tcc_dir)),
            HarnessId::Droid => Box::new(DroidAdapter::with_dir(tcc_dir)),
            HarnessId::Grok => Box::new(GrokAdapter::with_dir(tcc_dir)),
            HarnessId::Dsh => Box::new(DshAdapter::with_dir(tcc_dir)),
            HarnessId::Hermes => Box::new(HermesAdapter::with_dir(tcc_dir)),
            HarnessId::Devin => Box::new(DevinAdapter::with_dir(tcc_dir)),
            HarnessId::MinimaxCode => Box::new(MiniMaxCodeAdapter::with_dir(tcc_dir)),
            HarnessId::Dim => Box::new(SecondarySqliteAdapter::dim().with_dir(tcc_dir)),
            HarnessId::Liveagent => Box::new(LiveAgentAdapter::with_dir(tcc_dir)),
            HarnessId::Alma => Box::new(SecondarySqliteAdapter::alma().with_dir(tcc_dir)),
            HarnessId::Openmausbot => {
                Box::new(SecondarySqliteAdapter::openmausbot().with_dir(tcc_dir))
            }
            HarnessId::Catpaw => Box::new(SecondarySqliteAdapter::catpaw().with_dir(tcc_dir)),
            HarnessId::T3code => Box::new(T3CodeAdapter::with_dir(tcc_dir)),
            other => panic!("unexpected non-Tier2 harness {other}"),
        }
    };

    let native_restore_harnesses: BTreeSet<HarnessId> = BTreeSet::from([
        HarnessId::Zcode,
        HarnessId::Workbuddy,
        HarnessId::WorkbuddyAi,
        HarnessId::Codebuddy,
        HarnessId::Qoder,
        HarnessId::QoderCn,
        HarnessId::Omp,
        HarnessId::Stepcode,
    ]);

    for (idx, &hid) in ALL_24_TIER2.iter().enumerate() {
        let tcc_parent = &tcc_roots[idx % tcc_roots.len()];
        let tcc_target = tcc_parent.join(format!("tcc-probe-{}", hid.as_str()));
        let adapter = make_tcc_adapter(hid, tcc_target.clone());

        // 1. detect() skips TCC without probing
        let det = adapter.detect(&base_env).await.unwrap();
        assert!(
            !det.detected,
            "{hid} detect() must NOT probe TCC path {}",
            tcc_target.display()
        );

        // 2. list_sessions() skips TCC without probing
        let listed = adapter
            .list_sessions(&ListFilter {
                env: Some(base_env.clone()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(listed.is_empty(), "{hid} list_sessions() must skip TCC path");

        // 3. export_session() MUST return AdapterError::TccProtectedPath
        let exp_err = adapter
            .export_session(
                "any-session",
                &ExportOptions {
                    env: Some(base_env.clone()),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(
            matches!(exp_err, AdapterError::TccProtectedPath { .. }),
            "expected TccProtectedPath on {hid} export_session, got: {exp_err:?}"
        );

        let snap = make_minimal_snapshot(hid, "550e8400-e29b-41d4-a716-446655440999", "TCC Guard");

        // 4. Native-restore adapters MUST return TccProtectedPath when native dir is TCC-protected
        if native_restore_harnesses.contains(&hid) {
            for mode in [RestoreMode::Auto, RestoreMode::Native] {
                let err = adapter
                    .restore_head(
                        &snap,
                        &RestoreOptions {
                            env: Some(base_env.clone()),
                            mode,
                            ..Default::default()
                        },
                    )
                    .await
                    .unwrap_err();
                assert!(
                    matches!(err, AdapterError::TccProtectedPath { .. }),
                    "expected TccProtectedPath on {hid} restore ({mode:?}), got: {err:?}"
                );
            }
        }

        // 5. Handoff restore into EVERY TCC folder (Documents, Desktop, Downloads, Mobile Documents)
        //    MUST return TccProtectedPath and never create the directory
        let tcc_handoff_out = tcc_roots[(idx + 1) % tcc_roots.len()]
            .join(format!("tcc-handoff-{}", hid.as_str()));
        let ho_err = adapter
            .restore_head(
                &snap,
                &RestoreOptions {
                    env: Some(base_env.clone()),
                    mode: RestoreMode::Handoff,
                    out_dir: Some(tcc_handoff_out.clone()),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(
            matches!(ho_err, AdapterError::TccProtectedPath { .. }),
            "expected TccProtectedPath on {hid} handoff restore, got: {ho_err:?}"
        );
        assert!(
            !tcc_target.exists() && !tcc_handoff_out.exists(),
            "{hid} must NOT create TCC-protected directories"
        );
    }

    // 6. Also verify env-var overrides into ~/Documents return TccProtectedPath on registry adapters
    let tcc_docs = home.join("Documents/env-tcc-target");
    let tcc_env = base_env
        .clone()
        .with_env("ZCODE_HOME", tcc_docs.to_string_lossy().into_owned())
        .with_env("WORKBUDDY_DIR", tcc_docs.to_string_lossy().into_owned())
        .with_env("WORKBUDDY_AI_CONFIG_DIR", tcc_docs.to_string_lossy().into_owned())
        .with_env("CODEBUDDY_CONFIG_DIR", tcc_docs.to_string_lossy().into_owned())
        .with_env("CLAUDE_DESKTOP_DIR", tcc_docs.to_string_lossy().into_owned())
        .with_env("QODER_CONFIG_DIR", tcc_docs.to_string_lossy().into_owned())
        .with_env("QODERCN_CONFIG_DIR", tcc_docs.to_string_lossy().into_owned())
        .with_env("OMP_HOME", tcc_docs.to_string_lossy().into_owned())
        .with_env("STEP_CODING_AGENT_DIR", tcc_docs.to_string_lossy().into_owned())
        .with_env("SLOCK_HOME", tcc_docs.to_string_lossy().into_owned())
        .with_env("CINDY_DATA_DIR", tcc_docs.to_string_lossy().into_owned())
        .with_env("CLINE_SESSION_DATA_DIR", tcc_docs.to_string_lossy().into_owned())
        .with_env("FACTORY_HOME_OVERRIDE", tcc_docs.to_string_lossy().into_owned())
        .with_env("GROK_HOME", tcc_docs.to_string_lossy().into_owned())
        .with_env("DSH_HOME", tcc_docs.to_string_lossy().into_owned())
        .with_env("HERMES_HOME", tcc_docs.to_string_lossy().into_owned())
        .with_env("DEVIN_SESSIONS_DIR", tcc_docs.to_string_lossy().into_owned())
        .with_env("MINIMAX_DATA_DIR", tcc_docs.to_string_lossy().into_owned())
        .with_env("DIMCODE_HOME", tcc_docs.to_string_lossy().into_owned())
        .with_env("LIVEAGENT_HOME", tcc_docs.to_string_lossy().into_owned())
        .with_env("ALMA_DATA_DIR", tcc_docs.to_string_lossy().into_owned())
        .with_env("OMB_DATA_DIR", tcc_docs.to_string_lossy().into_owned())
        .with_env("CATPAW_DATA_DIR", tcc_docs.to_string_lossy().into_owned())
        .with_env("T3CODE_HOME", tcc_docs.to_string_lossy().into_owned())
        .with_env("T3CODE_STATE_DIR", tcc_docs.to_string_lossy().into_owned());

    let reg = AdapterRegistry::with_all_defaults(tcc_env.clone());
    for &hid in &ALL_24_TIER2 {
        let adapter = reg.get(hid).unwrap();
        assert!(!adapter.detect(&tcc_env).await.unwrap().detected);
        let err = adapter
            .export_session(
                "missing",
                &ExportOptions {
                    env: Some(tcc_env.clone()),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(
            matches!(err, AdapterError::TccProtectedPath { .. }),
            "env-var TCC guard failed for {hid}: got {err:?}"
        );
    }
    assert!(!tcc_docs.exists());
}

// ===========================================================================
// 11. T3 Code (#14): Orchestrator V2 + Legacy V1 SQLite WAL, Lineage/Subagent/
//     Handoff Filtering, Worktree/Branch Mapping, TokenUsage, Merge & Handoff
// ===========================================================================

#[tokio::test]
async fn t3code_v2_v1_wal_lineage_worktree_usage_merge_and_handoff() {
    let home = TempDir::new().unwrap();
    let repo_root = TempDir::new().unwrap();
    let worktree_dir = TempDir::new().unwrap();
    let repo_root_str = repo_root.path().to_string_lossy().into_owned();
    let worktree_str = worktree_dir.path().to_string_lossy().into_owned();

    let userdata = home.path().join(".t3/userdata");
    fs::create_dir_all(&userdata).unwrap();
    let v2_db_path = userdata.join("statev2.sqlite");
    let v1_db_path = userdata.join("state.sqlite");

    // Keep an active WAL writer open while T3CodeAdapter reads strictly read-only!
    let v2_writer = Connection::open(&v2_db_path).unwrap();
    v2_writer
        .execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA wal_autocheckpoint = 0;
             CREATE TABLE projection_projects (
                project_id TEXT PRIMARY KEY,
                title TEXT,
                workspace_root TEXT,
                deleted_at TEXT
             );
             CREATE TABLE orchestration_v2_projection_threads (
                thread_id TEXT PRIMARY KEY,
                project_id TEXT,
                title TEXT,
                default_provider TEXT,
                active_provider_thread_id TEXT,
                created_at TEXT,
                updated_at TEXT,
                archived_at TEXT,
                deleted_at TEXT,
                payload_json TEXT
             );
             CREATE TABLE orchestration_v2_projection_messages (
                message_id TEXT PRIMARY KEY,
                thread_id TEXT,
                run_id TEXT,
                node_id TEXT,
                role TEXT,
                streaming INTEGER,
                created_at TEXT,
                updated_at TEXT,
                payload_json TEXT
             );
             CREATE TABLE orchestration_v2_projection_turn_items (
                turn_item_id TEXT PRIMARY KEY,
                thread_id TEXT,
                run_id TEXT,
                node_id TEXT,
                provider_turn_id TEXT,
                ordinal INTEGER,
                type TEXT,
                status TEXT,
                updated_at TEXT,
                payload_json TEXT
             );
             CREATE TABLE orchestration_v2_projection_runs (
                run_id TEXT PRIMARY KEY,
                thread_id TEXT,
                ordinal INTEGER,
                provider TEXT,
                payload_json TEXT
             );
             CREATE TABLE orchestration_v2_projection_provider_sessions (
                provider_session_id TEXT PRIMARY KEY,
                thread_id TEXT,
                provider TEXT,
                driver TEXT,
                model TEXT,
                updated_at TEXT,
                payload_json TEXT
             );
             CREATE TABLE orchestration_v2_projection_provider_turns (
                provider_turn_id TEXT PRIMARY KEY,
                thread_id TEXT,
                status TEXT,
                payload_json TEXT
             );",
        )
        .unwrap();

    // Project row
    v2_writer
        .execute(
            "INSERT INTO projection_projects VALUES ('proj-huma', 'huma', ?1, NULL)",
            [&repo_root_str],
        )
        .unwrap();

    // 1. Main v2 thread with worktreePath, branch, runs, provider_turns TokenUsage, reasoning, tools, checkpoint, deduped + supplemental messages
    let main_payload = json!({
        "createdBy": "user",
        "worktreePath": worktree_str,
        "branch": "t3/feat-sync",
        "modelSelection": { "instanceId": "antigravity", "model": "gemini-4-neon" },
        "lineage": { "parentThreadId": null, "relationshipToParent": null }
    })
    .to_string();
    v2_writer
        .execute(
            "INSERT INTO orchestration_v2_projection_threads
             VALUES ('t3-main', 'proj-huma', 'Add T3 Code Support', 'antigravity', 'pt-1',
                     '2026-12-07T06:00:00.000Z', '2026-12-07T06:10:00.000Z', NULL, NULL, ?1)",
            [&main_payload],
        )
        .unwrap();

    v2_writer
        .execute(
            "INSERT INTO orchestration_v2_projection_runs VALUES ('run-1', 't3-main', 1, 'antigravity', ?1)",
            [json!({
                "modelSelection": { "instanceId": "antigravity", "model": "gemini-4-neon" }
            })
            .to_string()],
        )
        .unwrap();

    v2_writer
        .execute(
            "INSERT INTO orchestration_v2_projection_provider_sessions
             VALUES ('ps-1', 't3-main', 'antigravity', 'antigravity', NULL, '2026-12-07T06:10:00.000Z', ?1)",
            [json!({ "cwd": worktree_str, "model": "gemini-4-neon" }).to_string()],
        )
        .unwrap();

    v2_writer
        .execute(
            "INSERT INTO orchestration_v2_projection_provider_turns
             VALUES ('pturn-1', 't3-main', 'completed', ?1)",
            [json!({
                "model": "gemini-4-neon",
                "turnTokenUsage": {
                    "inputTokens": 12000,
                    "outputTokens": 1500,
                    "cachedInputTokens": 8000,
                    "usageStatus": "complete"
                }
            })
            .to_string()],
        )
        .unwrap();

    // Messages table has BOTH messages already mirrored in turn_items (must NOT duplicate) AND one queued user message not in turn_items (must supplement)
    v2_writer
        .execute(
            "INSERT INTO orchestration_v2_projection_messages
             VALUES ('m-u1', 't3-main', 'run-1', 'n-1', 'user', 0, '2026-12-07T06:00:01.000Z', '2026-12-07T06:00:01.000Z', ?1)",
            [json!({ "text": "Inspect statev2.sqlite schema" }).to_string()],
        )
        .unwrap();
    v2_writer
        .execute(
            "INSERT INTO orchestration_v2_projection_messages
             VALUES ('m-a1', 't3-main', 'run-1', 'n-2', 'assistant', 0, '2026-12-07T06:05:00.000Z', '2026-12-07T06:05:00.000Z', ?1)",
            [json!({ "text": "Added T3 Code adapter cleanly." }).to_string()],
        )
        .unwrap();
    v2_writer
        .execute(
            "INSERT INTO orchestration_v2_projection_messages
             VALUES ('m-u2-extra', 't3-main', 'run-2', 'n-3', 'user', 0, '2026-12-07T06:09:00.000Z', '2026-12-07T06:09:00.000Z', ?1)",
            [json!({ "text": "Follow-up queued message" }).to_string()],
        )
        .unwrap();

    // Turn items: user_message, internal workspace-preparation (skipped), reasoning, command_execution, dynamic_tool, file_change, file_search, web_search, system_notice, assistant_message, checkpoint (skipped)
    let turn_items = [
        (
            "turn-item:message:m-u1",
            None::<&str>,
            1000001i64,
            "user_message",
            "completed",
            json!({
                "messageId": "m-u1",
                "text": "Inspect statev2.sqlite schema",
                "startedAt": "2026-12-07T06:00:01.000Z"
            }),
        ),
        (
            "turn-item:provider:antigravity:native-item:workspace-preparation:run-1",
            None,
            1000002,
            "command_execution",
            "completed",
            json!({
                "nativeItemRef": null,
                "input": "Preparing workspace",
                "output": "Workspace preparation completed.",
                "exitCode": 0,
                "startedAt": "2026-12-07T06:00:02.000Z"
            }),
        ),
        (
            "ti-notice",
            None,
            1000003,
            "system_notice",
            "completed",
            json!({
                "title": "Branch note",
                "message": "Using t3/feat-sync",
                "startedAt": "2026-12-07T06:00:03.000Z"
            }),
        ),
        (
            "ti-reason",
            Some("pturn-1"),
            1000004,
            "reasoning",
            "completed",
            json!({
                "text": "Checking projection tables and WAL sidecars.",
                "startedAt": "2026-12-07T06:00:10.000Z"
            }),
        ),
        (
            "ti-cmd",
            Some("pturn-1"),
            1000005,
            "command_execution",
            "completed",
            json!({
                "nativeItemRef": { "driver": "antigravity", "nativeId": "call_cmd_1" },
                "input": "cargo test -p huma-adapters",
                "output": "test result: ok",
                "exitCode": 0,
                "startedAt": "2026-12-07T06:01:00.000Z"
            }),
        ),
        (
            "ti-tool",
            Some("pturn-1"),
            1000006,
            "dynamic_tool",
            "completed",
            json!({
                "nativeItemRef": { "driver": "antigravity", "nativeId": "call_read_1" },
                "toolName": "Read",
                "input": { "path": "crates/huma-core/src/ids.rs" },
                "startedAt": "2026-12-07T06:02:00.000Z"
            }),
        ),
        (
            "ti-filechange",
            Some("pturn-1"),
            1000007,
            "file_change",
            "completed",
            json!({
                "nativeItemRef": { "driver": "antigravity", "nativeId": "call_edit_1" },
                "fileName": "/repo/crates/huma-core/src/ids.rs",
                "startedAt": "2026-12-07T06:03:00.000Z"
            }),
        ),
        (
            "ti-search",
            Some("pturn-1"),
            1000008,
            "file_search",
            "completed",
            json!({
                "pattern": "HarnessId",
                "path": "crates",
                "startedAt": "2026-12-07T06:03:30.000Z"
            }),
        ),
        (
            "ti-web",
            Some("pturn-1"),
            1000009,
            "web_search",
            "completed",
            json!({
                "query": "pingdotgg t3code",
                "startedAt": "2026-12-07T06:04:00.000Z"
            }),
        ),
        (
            "turn-item:message:m-a1",
            Some("pturn-1"),
            1000010,
            "assistant_message",
            "completed",
            json!({
                "messageId": "m-a1",
                "text": "Added T3 Code adapter cleanly.",
                "startedAt": "2026-12-07T06:05:00.000Z"
            }),
        ),
        (
            "ti-cp",
            None,
            1000011,
            "checkpoint",
            "completed",
            json!({
                "checkpointId": "cp-1",
                "files": [],
                "startedAt": "2026-12-07T06:05:01.000Z"
            }),
        ),
    ];
    for (id, ptid, ord, typ, st, payload) in turn_items {
        v2_writer
            .execute(
                "INSERT INTO orchestration_v2_projection_turn_items
                 VALUES (?1, 't3-main', 'run-1', 'n-1', ?2, ?3, ?4, ?5, '2026-12-07T06:05:00.000Z', ?6)",
                rusqlite::params![id, ptid, ord, typ, st, payload.to_string()],
            )
            .unwrap();
    }

    // 2. Interrupted run thread (no assistant_message; only reasoning + tool_call + run_interrupt_result) + no worktreePath (falls back to project workspace_root)
    v2_writer
        .execute(
            "INSERT INTO orchestration_v2_projection_threads
             VALUES ('t3-interrupted', 'proj-huma', 'Interrupted Run', 'codex', NULL,
                     '2026-12-07T05:00:00.000Z', '2026-12-07T05:05:00.000Z', NULL, NULL, ?1)",
            [json!({
                "createdBy": "user",
                "branch": "main",
                "worktreePath": null,
                "modelSelection": { "instanceId": "codex", "model": "gpt-5.2" }
            })
            .to_string()],
        )
        .unwrap();
    v2_writer
        .execute(
            "INSERT INTO orchestration_v2_projection_provider_turns VALUES ('pturn-int', 't3-interrupted', 'interrupted', ?1)",
            [json!({ "turnTokenUsage": { "inputTokens": 500, "outputTokens": 120 } }).to_string()],
        )
        .unwrap();
    v2_writer
        .execute(
            "INSERT INTO orchestration_v2_projection_turn_items
             VALUES ('int-u1', 't3-interrupted', 'run-int', 'n1', NULL, 1, 'user_message', 'completed', '2026-12-07T05:00:01.000Z', ?1)",
            [json!({ "messageId": "m-int-u1", "text": "Run long migration", "startedAt": "2026-12-07T05:00:01.000Z" }).to_string()],
        )
        .unwrap();
    v2_writer
        .execute(
            "INSERT INTO orchestration_v2_projection_turn_items
             VALUES ('int-r1', 't3-interrupted', 'run-int', 'n1', 'pturn-int', 2, 'reasoning', 'completed', '2026-12-07T05:01:00.000Z', ?1)",
            [json!({ "text": "Planning migration steps", "startedAt": "2026-12-07T05:01:00.000Z" }).to_string()],
        )
        .unwrap();
    v2_writer
        .execute(
            "INSERT INTO orchestration_v2_projection_turn_items
             VALUES ('int-t1', 't3-interrupted', 'run-int', 'n1', 'pturn-int', 3, 'dynamic_tool', 'completed', '2026-12-07T05:02:00.000Z', ?1)",
            [json!({ "toolName": "Bash", "input": { "cmd": "ls" }, "startedAt": "2026-12-07T05:02:00.000Z" }).to_string()],
        )
        .unwrap();
    v2_writer
        .execute(
            "INSERT INTO orchestration_v2_projection_turn_items
             VALUES ('int-stop', 't3-interrupted', 'run-int', 'n1', NULL, 4, 'run_interrupt_result', 'interrupted', '2026-12-07T05:03:00.000Z', ?1)",
            [json!({ "message": "Stopped by user", "startedAt": "2026-12-07T05:03:00.000Z" }).to_string()],
        )
        .unwrap();

    // 3. Deleted thread (column deleted_at) — MUST be skipped
    v2_writer
        .execute(
            "INSERT INTO orchestration_v2_projection_threads
             VALUES ('t3-deleted', 'proj-huma', 'Deleted Thread', 'codex', NULL,
                     '2026-12-07T04:00:00.000Z', '2026-12-07T04:01:00.000Z', NULL, '2026-12-07T04:02:00.000Z', ?1)",
            [json!({ "createdBy": "user" }).to_string()],
        )
        .unwrap();
    v2_writer
        .execute(
            "INSERT INTO orchestration_v2_projection_messages
             VALUES ('m-del', 't3-deleted', 'r-del', 'n-del', 'user', 0, '2026-12-07T04:00:05.000Z', '2026-12-07T04:00:05.000Z', ?1)",
            [json!({ "text": "Should not appear" }).to_string()],
        )
        .unwrap();

    // 4. Empty system placeholder thread — MUST be skipped
    v2_writer
        .execute(
            "INSERT INTO orchestration_v2_projection_threads
             VALUES ('t3-sys-empty', 'proj-huma', 'New thread', 'codex', NULL,
                     '2026-12-07T03:00:00.000Z', '2026-12-07T03:00:00.000Z', NULL, NULL, ?1)",
            [json!({ "createdBy": "system" }).to_string()],
        )
        .unwrap();

    // 5. All 5 exclusion types controlled by `ListFilter::include_subagents`
    let excluded_cases = [
        (
            "t3-subagent",
            "Subagent Thread",
            json!({
                "createdBy": "agent",
                "lineage": { "parentThreadId": "t3-main", "relationshipToParent": "subagent" }
            }),
        ),
        (
            "t3-sidechat",
            "Side Chat Thread",
            json!({
                "createdBy": "user",
                "lineage": { "parentThreadId": "t3-main", "sideChat": true }
            }),
        ),
        (
            "t3-workflow",
            "Workflow Step Thread",
            json!({
                "createdBy": "system",
                "lineage": { "parentThreadId": "t3-main", "workflowStep": 1 }
            }),
        ),
        (
            "t3-delegated",
            "Delegated Thread",
            json!({
                "createdBy": "agent",
                "delegatedFrom": { "threadId": "t3-main" }
            }),
        ),
        (
            "t3-departed",
            "Departed Handoff Thread",
            json!({
                "createdBy": "user",
                "handoff": { "state": "departed", "parentThreadId": "t3-main" }
            }),
        ),
    ];
    for (tid, title, payload) in excluded_cases {
        v2_writer
            .execute(
                "INSERT INTO orchestration_v2_projection_threads
                 VALUES (?1, 'proj-huma', ?2, 'codex', NULL,
                         '2026-12-07T02:00:00.000Z', '2026-12-07T02:05:00.000Z', NULL, NULL, ?3)",
                rusqlite::params![tid, title, payload.to_string()],
            )
            .unwrap();
        v2_writer
            .execute(
                "INSERT INTO orchestration_v2_projection_messages
                 VALUES (?1, ?2, 'r-x', 'n-x', 'user', 0, '2026-12-07T02:00:05.000Z', '2026-12-07T02:00:05.000Z', ?3)",
                rusqlite::params![format!("m-{tid}"), tid, json!({ "text": title }).to_string()],
            )
            .unwrap();
    }

    // 6. Legacy v1 DB (`state.sqlite`) with:
    //    - an overlapping `t3-main` (1 message — MUST lose to v2 `t3-main`)
    //    - a v1-only thread `t3-legacy-v1` (MUST appear in merged list & export)
    {
        let v1_conn = Connection::open(&v1_db_path).unwrap();
        v1_conn
            .execute_batch(
                "CREATE TABLE projection_projects (
                    project_id TEXT PRIMARY KEY,
                    title TEXT,
                    workspace_root TEXT,
                    deleted_at TEXT
                 );
                 CREATE TABLE projection_threads (
                    thread_id TEXT PRIMARY KEY,
                    project_id TEXT,
                    title TEXT,
                    branch TEXT,
                    worktree_path TEXT,
                    model_selection_json TEXT,
                    created_at TEXT,
                    updated_at TEXT,
                    archived_at TEXT,
                    deleted_at TEXT
                 );
                 CREATE TABLE projection_thread_messages (
                    message_id TEXT PRIMARY KEY,
                    thread_id TEXT,
                    role TEXT,
                    text TEXT,
                    created_at TEXT,
                    attachments_json TEXT
                 );
                 CREATE TABLE projection_thread_sessions (
                    thread_id TEXT PRIMARY KEY,
                    provider_name TEXT
                 );",
            )
            .unwrap();
        v1_conn
            .execute(
                "INSERT INTO projection_projects VALUES ('proj-huma', 'huma', ?1, NULL)",
                [&repo_root_str],
            )
            .unwrap();
        v1_conn
            .execute(
                "INSERT INTO projection_threads
                 VALUES ('t3-main', 'proj-huma', 'Stale V1 Copy', 'old-branch', NULL, NULL,
                         '2026-12-01T00:00:00.000Z', '2026-12-01T00:01:00.000Z', NULL, NULL)",
                [],
            )
            .unwrap();
        v1_conn
            .execute(
                "INSERT INTO projection_thread_messages
                 VALUES ('v1-stale-m1', 't3-main', 'user', 'Old v1 text', '2026-12-01T00:00:05.000Z', '[]')",
                [],
            )
            .unwrap();
        v1_conn
            .execute(
                "INSERT INTO projection_threads
                 VALUES ('t3-legacy-v1', 'proj-huma', 'Legacy V1 Session', 'v1-branch', NULL, ?1,
                         '2026-11-10T10:00:00.000Z', '2026-11-10T10:05:00.000Z', NULL, NULL)",
                [json!({ "provider": "anthropic", "model": "claude-sonnet-4" }).to_string()],
            )
            .unwrap();
        v1_conn
            .execute(
                "INSERT INTO projection_thread_sessions VALUES ('t3-legacy-v1', 'anthropic')",
                [],
            )
            .unwrap();
        v1_conn
            .execute(
                "INSERT INTO projection_thread_messages
                 VALUES ('v1-m1', 't3-legacy-v1', 'user', 'Explain v1 layout', '2026-11-10T10:00:10.000Z', '[]')",
                [],
            )
            .unwrap();
        v1_conn
            .execute(
                "INSERT INTO projection_thread_messages
                 VALUES ('v1-m2', 't3-legacy-v1', 'assistant', 'Uses projection_threads.', '2026-11-10T10:01:00.000Z', '[]')",
                [],
            )
            .unwrap();
    }

    // Confirm WAL sidecar exists and stays unmutated by our read-only reads
    let wal_path = userdata.join("statev2.sqlite-wal");
    assert!(wal_path.is_file(), "expected live WAL sidecar to exist");
    let wal_bytes_before = fs::read(&wal_path).unwrap();

    let env = AdapterEnv::with_home(home.path()).with_macos(true);
    let adapter = T3CodeAdapter::with_env(env.clone());

    // Detection prefers statev2.sqlite
    let det = adapter.detect(&env).await.unwrap();
    assert!(det.detected);
    assert_eq!(det.data_dir.as_deref(), Some(v2_db_path.as_path()));

    // Default list excludes deleted, empty system stub, and all 5 subagent/sidechat/workflow/delegated/departed threads
    let listed = adapter
        .list_sessions(&ListFilter {
            env: Some(env.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    let listed_ids: Vec<&str> = listed.iter().map(|s| s.conversation_id.as_str()).collect();
    assert_eq!(listed_ids, vec!["t3-main", "t3-interrupted", "t3-legacy-v1"]);

    // Verify worktreePath preferred over workspace_root, and BOTH present in workspace_paths
    let main_sum = &listed[0];
    assert_eq!(main_sum.project_path.as_deref(), Some(worktree_str.as_str()));
    assert_eq!(
        main_sum.workspace_paths,
        vec![worktree_str.clone(), repo_root_str.clone()]
    );
    // Project filter matches BOTH main repo workspace_root and worktreePath!
    let by_repo = adapter
        .list_sessions(&ListFilter {
            env: Some(env.clone()),
            project_path: Some(repo_root_str.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(by_repo.len(), 3);
    let by_wt = adapter
        .list_sessions(&ListFilter {
            env: Some(env.clone()),
            project_path: Some(worktree_str.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(by_wt.len(), 1);
    assert_eq!(by_wt[0].conversation_id, "t3-main");

    // Thread without worktreePath falls back to projection_projects.workspace_root
    let int_sum = &listed[1];
    assert_eq!(int_sum.project_path.as_deref(), Some(repo_root_str.as_str()));
    assert_eq!(int_sum.workspace_paths, vec![repo_root_str.clone()]);

    // include_subagents = true exposes all 5 excluded threads with parent_conversation_id populated
    let with_sub = adapter
        .list_sessions(&ListFilter {
            env: Some(env.clone()),
            include_subagents: true,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(with_sub.len(), 8);
    for sub_id in [
        "t3-subagent",
        "t3-sidechat",
        "t3-workflow",
        "t3-delegated",
        "t3-departed",
    ] {
        let entry = with_sub
            .iter()
            .find(|s| s.conversation_id == sub_id)
            .unwrap_or_else(|| panic!("expected {sub_id} when include_subagents=true"));
        assert_eq!(
            entry.parent_conversation_id.as_deref(),
            Some("t3-main"),
            "parent_conversation_id missing for {sub_id}"
        );
    }

    // Export main v2 thread: rich turns, zero dupes, reasoning, 5 tool calls (workspace-prep & checkpoint skipped), TokenUsage, branch, worktree
    let exp_main = adapter
        .export_session(
            "t3-main",
            &ExportOptions {
                env: Some(env.clone()),
                include_tool_results: true,
                include_system_messages: false,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(exp_main.harness, HarnessId::T3code);
    assert_eq!(exp_main.title, "Add T3 Code Support");
    assert_eq!(exp_main.project_path.as_deref(), Some(worktree_str.as_str()));
    assert_eq!(
        exp_main.workspace_paths,
        vec![worktree_str.clone(), repo_root_str.clone()]
    );
    assert_eq!(exp_main.code_branch.as_deref(), Some("t3/feat-sync"));
    // Exactly 3 turns: user (m-u1), assistant (m-a1 with thinking + 5 tools + usage), supplemental user (m-u2-extra).
    // NO duplicate m-u1/m-a1, NO system_notice (include_system_messages=false), NO checkpoint!
    assert_eq!(exp_main.turns.len(), 3);
    assert_eq!(exp_main.turns[0].role, TurnRole::User);
    assert_eq!(exp_main.turns[0].content, "Inspect statev2.sqlite schema");
    assert_eq!(exp_main.turns[1].role, TurnRole::Assistant);
    assert_eq!(exp_main.turns[1].content, "Added T3 Code adapter cleanly.");
    assert_eq!(
        exp_main.turns[1].thinking.as_deref(),
        Some("Checking projection tables and WAL sidecars.")
    );
    assert_eq!(
        exp_main.turns[1].model.as_deref(),
        Some("antigravity/gemini-4-neon")
    );
    assert_eq!(exp_main.turns[1].tool_calls.len(), 5);
    assert_eq!(exp_main.turns[1].tool_calls[0].name, "command_execution");
    assert_eq!(
        exp_main.turns[1].tool_calls[0].output,
        Some(json!("test result: ok"))
    );
    assert_eq!(exp_main.turns[1].tool_calls[1].name, "Read");
    assert_eq!(exp_main.turns[1].tool_calls[2].name, "file_change");
    assert_eq!(
        exp_main.turns[1].tool_calls[2].arguments,
        Some(json!({ "fileName": "/repo/crates/huma-core/src/ids.rs" }))
    );
    assert_eq!(exp_main.turns[1].tool_calls[3].name, "file_search");
    assert_eq!(exp_main.turns[1].tool_calls[4].name, "web_search");
    let usage = exp_main.turns[1].usage.as_ref().expect("TokenUsage extracted");
    assert_eq!(usage.input_tokens, Some(12000));
    assert_eq!(usage.output_tokens, Some(1500));
    assert_eq!(usage.cache_read_tokens, Some(8000));
    assert_eq!(usage.total_tokens, Some(13500));
    assert_eq!(exp_main.turns[2].role, TurnRole::User);
    assert_eq!(exp_main.turns[2].content, "Follow-up queued message");

    // include_system_messages = true includes system_notice
    let exp_with_sys = adapter
        .export_session(
            "t3-main",
            &ExportOptions {
                env: Some(env.clone()),
                include_system_messages: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(exp_with_sys.turns.len(), 4);
    assert_eq!(exp_with_sys.turns[1].role, TurnRole::System);
    assert!(exp_with_sys.turns[1].content.contains("Branch note"));

    // Export interrupted run: flushed tool-only assistant turn carries TurnStatus::Cancelled & TokenUsage
    let exp_int = adapter
        .export_session(
            "t3-interrupted",
            &ExportOptions {
                env: Some(env.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(exp_int.turns.len(), 2);
    assert_eq!(exp_int.turns[1].role, TurnRole::Assistant);
    assert_eq!(exp_int.turns[1].turn_type, TurnType::ToolCall);
    assert_eq!(exp_int.turns[1].status, TurnStatus::Cancelled);
    assert_eq!(exp_int.turns[1].content, "[Tool calls: Bash]");
    assert_eq!(
        exp_int.turns[1].thinking.as_deref(),
        Some("Planning migration steps")
    );
    assert_eq!(
        exp_int.turns[1].usage.as_ref().and_then(|u| u.total_tokens),
        Some(620)
    );

    // Export legacy v1 thread
    let exp_v1 = adapter
        .export_session(
            "t3-legacy-v1",
            &ExportOptions {
                env: Some(env.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(exp_v1.title, "Legacy V1 Session");
    assert_eq!(exp_v1.code_branch.as_deref(), Some("v1-branch"));
    assert_eq!(exp_v1.turns.len(), 2);
    assert_eq!(
        exp_v1.turns[1].model.as_deref(),
        Some("anthropic/claude-sonnet-4")
    );

    // Verify WAL sidecar was NOT mutated by read-only reads
    assert_eq!(
        fs::read(&wal_path).unwrap(),
        wal_bytes_before,
        "read-only WAL access must never mutate live -wal file"
    );
    drop(v2_writer);

    // Verify T3CODE_STATE_DIR pointing directly at userdata works
    let env_state_dir = AdapterEnv::with_home(TempDir::new().unwrap().path())
        .with_macos(true)
        .with_env("T3CODE_STATE_DIR", userdata.to_string_lossy().into_owned());
    let state_adapter = T3CodeAdapter::with_env(env_state_dir.clone());
    assert!(state_adapter.detect(&env_state_dir).await.unwrap().detected);
    assert_eq!(
        state_adapter
            .list_sessions(&ListFilter {
                env: Some(env_state_dir),
                ..Default::default()
            })
            .await
            .unwrap()
            .len(),
        3
    );

    // Verify ~/.t3/bin/t3 detection signal on clean home without DBs
    let bin_home = TempDir::new().unwrap();
    make_fake_executable(&bin_home.path().join(".t3/bin"), "t3");
    let bin_env = AdapterEnv::with_home(bin_home.path()).with_macos(true);
    let bin_det = T3CodeAdapter::with_env(bin_env.clone())
        .detect(&bin_env)
        .await
        .unwrap();
    assert!(bin_det.detected);
    assert_eq!(
        bin_det.data_dir.as_deref(),
        Some(bin_home.path().join(".t3/bin/t3").as_path())
    );

    // Verify RestoreMode::Handoff
    let snap = exported_to_hydrated_snapshot(&exp_main, "main", "mac-t3");
    let ho_out = TempDir::new().unwrap();
    let ho = adapter
        .restore_head(
            &snap,
            &RestoreOptions {
                env: Some(env),
                target_project_path: Some(repo_root.path().to_path_buf()),
                target_conversation_id: Some("t3-fork-99".to_string()),
                out_dir: Some(ho_out.path().to_path_buf()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(ho.harness, HarnessId::T3code);
    assert_eq!(ho.mode, RestoreMode::Handoff);
    assert_eq!(ho.conversation_id.as_deref(), Some("t3-fork-99"));
    assert!(ho.handoff_path.as_ref().unwrap().is_file());
    let handoff_md = fs::read_to_string(ho.handoff_path.unwrap()).unwrap();
    assert!(handoff_md.contains("Add T3 Code Support"));
    assert!(handoff_md.contains("Added T3 Code adapter cleanly."));
}
