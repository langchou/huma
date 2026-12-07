//! Phase 1 §8 & §9 Acceptance & End-to-End Integration Tests:
//! - Zero-`git` idempotent `v1 -> v2` migration (`migrate_v1_repo`)
//! - Human-readable multi-head Git-layout export (`export_to_git_layout`)
//! - Full end-to-end `huma-core` pipeline wiring `DefaultDlpScanner` + `ingest_exported_session` +
//!   `LocalCasStore` + `V2Database` + `HWAL1` + `HUMAENC2` + `export_to_git_layout`.

use aes_gcm::{
    aead::{AeadInPlace, KeyInit},
    Aes256Gcm, Nonce,
};
use flate2::{write::GzEncoder, Compression};
use hmac::{Hmac, Mac};
use huma_core::cas::{CasStore, LocalCasStore};
use huma_core::crypto::{
    decrypt_humaenc2, encrypt_humaenc2, Argon2Config, PassphraseKeyProvider, X25519Identity,
    X25519KeyProvider, HUMACMP1_ALGO_GZIP, HUMACMP1_MAGIC, HUMAENC1_KDF_SCRYPT, HUMAENC1_MAGIC,
    HUMAENC1_VERSION_V1,
};
use huma_core::db::V2Database;
use huma_core::dlp::{
    DefaultDlpScanner, RULE_AWS_ACCESS_KEY_ID, RULE_GITHUB_TOKEN, RULE_STRIPE_LIVE_KEY,
};
use huma_core::error::CoreError;
use huma_core::export::{
    export_to_git_layout, sanitize_head_id, ExportGitOptions, ExportedProjectYaml,
    ExportedSessionMetaYaml, UnhydratedArtifactMarker,
};
use huma_core::fingerprint::ProjectIdentity;
use huma_core::hash::sha256_hex;
use huma_core::hlc::HlcClock;
use huma_core::ids::{HarnessId, HeadId, ProjectId, SessionId};
use huma_core::ingest::{
    create_explicit_fork, hydrate_head_snapshot, hydrate_head_snapshot_with_options,
    ingest_exported_session, ExplicitForkRequest, HydrateOptions, IngestArtifact, IngestRequest,
    IngestTurn,
};
use huma_core::migrate::{
    migrate_v1_repo, MigratedConfigSummary, MigrationOptions, MigrationPhase, MigrationProgress,
    MigrationReport, DEVICE_PATHS_FILENAME, MIGRATED_CONFIG_FILENAME, MIGRATION_REPORT_FILENAME,
};
use huma_core::model::{
    ArtifactKind, DlpActionTaken, DlpStatus, DlpTargetKind, ForkReason, HumaEvent, KeyScope,
    ProjectKind, SnapshotKind, ToolCall, TurnObject, TurnRole, TurnStatus, TurnType,
};
use huma_core::traits::{DlpPolicy, KeyProvider, PackEntryKind};
use huma_core::wal::{
    apply_hwal_segment_with_cas, deserialize_hwal_segment, drain_and_mark_outbox_to_hwal,
    serialize_hwal_segment, HwalEventPayload,
};
use scrypt::{scrypt as scrypt_kdf, Params as ScryptParams};
use serde_json::json;
use sha2::Sha256;
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::Path;

type HmacSha256 = Hmac<Sha256>;

// ---------------------------------------------------------------------------
// Synthetic v1 Fixture & Cryptographic Frame Helpers
// ---------------------------------------------------------------------------

fn write_text(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn write_bytes(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, bytes).unwrap();
}

fn snapshot_tree_digests(root: &Path) -> BTreeMap<String, (u64, String)> {
    let mut out = BTreeMap::new();
    collect_tree_digests(root, root, &mut out);
    out
}

fn collect_tree_digests(root: &Path, dir: &Path, out: &mut BTreeMap<String, (u64, String)>) {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap())
        .collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let ft = entry.file_type().unwrap();
        if ft.is_dir() {
            collect_tree_digests(root, &path, out);
        } else if ft.is_file() {
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            let bytes = fs::read(&path).unwrap();
            out.insert(rel, (bytes.len() as u64, sha256_hex(&bytes)));
        }
    }
}

/// Builds deterministic pseudo-random SQLite-like binary mirror bytes (> 300 KiB for multi-chunk FastCDC).
fn make_deterministic_db_bytes(seed: u64, len: usize) -> Vec<u8> {
    let mut buf = vec![0u8; len.max(64)];
    let header = b"SQLite format 3\0";
    buf[..header.len()].copy_from_slice(header);
    let mut state = seed ^ 0x9e37_79b9_7f4a_7c15;
    for b in &mut buf[header.len()..] {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        *b = (state & 0xFF) as u8;
    }
    buf
}

/// Builds a genuine SQLite database file containing `rows`, returning its raw bytes.
fn make_real_sqlite_bytes(rows: &[(&str, &str)]) -> Vec<u8> {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("conversation.db");
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode = DELETE;
             CREATE TABLE messages (id INTEGER PRIMARY KEY, role TEXT NOT NULL, body TEXT NOT NULL);",
        )
        .unwrap();
        for (role, body) in rows {
            conn.execute(
                "INSERT INTO messages (role, body) VALUES (?1, ?2)",
                rusqlite::params![role, body],
            )
            .unwrap();
        }
    }
    let bytes = fs::read(&db_path).unwrap();
    assert!(bytes.starts_with(b"SQLite format 3\0"));
    bytes
}

/// Wraps `raw` in a legacy v1 `HUMACMP1` gzip frame (`crypto/legacy.rs` compatible).
fn encode_legacy_humacmp1_gzip(raw: &[u8]) -> Vec<u8> {
    let mut enc = GzEncoder::new(Vec::new(), Compression::default());
    enc.write_all(raw).unwrap();
    let gz = enc.finish().unwrap();
    let mut out = Vec::with_capacity(9 + gz.len());
    out.extend_from_slice(HUMACMP1_MAGIC);
    out.push(HUMACMP1_ALGO_GZIP);
    out.extend_from_slice(&gz);
    out
}

/// Wraps `raw` in a legacy v1 `HUMAENC1` (scrypt + AES-256-GCM) frame over inner `HUMACMP1` gzip.
fn encode_legacy_humaenc1_passphrase(raw: &[u8], passphrase: &str) -> Vec<u8> {
    let inner = encode_legacy_humacmp1_gzip(raw);
    let salt = [0x42u8; 16];
    let iv = [0x24u8; 12];

    let params = ScryptParams::new(14, 8, 1, 32).unwrap();
    let mut derived = [0u8; 32];
    scrypt_kdf(passphrase.as_bytes(), &salt, &params, &mut derived).unwrap();

    let mut mac = <HmacSha256 as Mac>::new_from_slice(&derived).unwrap();
    mac.update(b"huma-key-check");
    let verifier = &mac.finalize().into_bytes()[..8];

    let mut header = Vec::with_capacity(46);
    header.extend_from_slice(HUMAENC1_MAGIC);
    header.push(HUMAENC1_VERSION_V1);
    header.push(HUMAENC1_KDF_SCRYPT);
    header.extend_from_slice(&salt);
    header.extend_from_slice(verifier);
    header.extend_from_slice(&iv);
    assert_eq!(header.len(), 46);

    let cipher = Aes256Gcm::new_from_slice(&derived).unwrap();
    let mut ciphertext = inner;
    let tag = cipher
        .encrypt_in_place_detached(Nonce::from_slice(&iv), &header, &mut ciphertext)
        .unwrap();

    let mut frame = Vec::with_capacity(62 + ciphertext.len());
    frame.extend_from_slice(&header);
    frame.extend_from_slice(tag.as_slice());
    frame.extend_from_slice(&ciphertext);
    frame
}

fn db_table_counts(db: &V2Database) -> BTreeMap<&'static str, i64> {
    let tables = [
        "projects",
        "sessions",
        "session_heads",
        "turns",
        "turn_parents",
        "snapshots",
        "snapshot_artifacts",
        "local_chunks",
        "session_tags",
        "local_head_bindings",
        "outbox_events",
        "fts_sessions",
        "fts_turns",
    ];
    db.with_raw_connection(|conn| {
        let mut counts = BTreeMap::new();
        for tbl in tables {
            let cnt: i64 = conn.query_row(&format!("SELECT COUNT(*) FROM {tbl}"), [], |r| {
                r.get(0)
            })?;
            counts.insert(tbl, cnt);
        }
        Ok(counts)
    })
    .unwrap()
}

struct SyntheticV1RepoFixture {
    local_device_id: String,
    git_project_id: String,
    dir_project_id: String,
    native_db_bytes: Vec<u8>,
    rc4_fresh_bytes: Vec<u8>,
    compressed_blob_bytes: Vec<u8>,
    encrypted_blob_bytes: Vec<u8>,
    legacy_passphrase: String,
    missing_blob_sha: String,
}

fn build_realistic_v1_home(v1_home: &Path) -> SyntheticV1RepoFixture {
    let local_device_id = "mac-studio-4a1b".to_string();
    let remote_device_id = "linux-workstation-9f0c".to_string();
    let git_project_id = "git-0123456789abcdef".to_string();
    let dir_project_id = "dir-fedcba9876543210".to_string();
    let legacy_passphrase = "legacy-v1-migration-secret-2026".to_string();

    // 1. config.json (preserving deviceId, remotes, enabled & explicitly-disabled harnesses)
    let config_json = json!({
        "schemaVersion": 1,
        "deviceId": local_device_id,
        "deviceName": "Mac Studio",
        "defaultBranch": "main",
        "autoSync": true,
        "defaultRemote": "r2-primary",
        "language": "zh-CN",
        "resourceProfile": "balanced",
        "harnesses": {
            "antigravity": { "detected": true, "enabled": true, "dataDir": "/Users/dev/.gemini/antigravity" },
            "claude-code": { "detected": true, "enabled": true, "dataDir": "/Users/dev/.claude" },
            "cursor": { "detected": true, "enabled": false, "dataDir": "/Users/dev/Library/Application Support/Cursor" }
        },
        "remotes": {
            "r2-primary": {
                "url": "s3://huma-vault/prod",
                "kind": "cf-r2",
                "endpoint": "https://acct.r2.cloudflarestorage.com",
                "region": "auto",
                "accountId": "acct-12345",
                "quota": { "preset": "r2-free", "warnPercent": 80, "onExceed": "rotate" },
                "updatedAt": "2026-11-20T08:00:00Z"
            }
        },
        "createdAt": "2026-10-01T00:00:00Z",
        "updatedAt": "2026-11-20T08:00:00Z"
    });
    write_text(
        &v1_home.join("config.json"),
        &format!("{}\n", serde_json::to_string_pretty(&config_json).unwrap()),
    );

    // 2. device-paths.json
    let device_paths_json = json!({
        "schemaVersion": 1,
        "projects": {
            "git-0123456789abcdef": {
                "primaryPath": "/Users/dev/code/huma",
                "paths": ["/Users/dev/code/huma"],
                "name": "huma",
                "lastAccessedAt": "2026-11-20T08:00:00Z"
            }
        }
    });
    write_text(
        &v1_home.join("device-paths.json"),
        &format!(
            "{}\n",
            serde_json::to_string_pretty(&device_paths_json).unwrap()
        ),
    );

    // 3. repo/huma.json
    write_text(
        &v1_home.join("repo/huma.json"),
        &format!(
            "{}\n",
            serde_json::to_string_pretty(&json!({
                "schemaVersion": 1,
                "blobThresholdBytes": 1048576,
                "createdAt": "2026-10-01T00:00:00Z"
            }))
            .unwrap()
        ),
    );

    // -----------------------------------------------------------------------
    // Project 1: git-0123456789abcdef (2 Chinese-titled sessions!)
    // -----------------------------------------------------------------------
    let git_proj_dir = v1_home.join("repo/projects").join(&git_project_id);
    write_text(
        &git_proj_dir.join("project.yaml"),
        "schemaVersion: 1\n\
         fingerprint: git-0123456789abcdef\n\
         name: huma\n\
         kind: git\n\
         gitRootCommit: 1111111111111111111111111111111111111111\n\
         gitRemoteUrl: github.com/huma/huma\n\
         harnesses:\n\
           - antigravity\n\
         createdAt: '2026-10-01T00:00:00Z'\n\
         updatedAt: '2026-11-20T10:00:00Z'\n",
    );

    // Session A: local device, pure-Chinese title, tool calls + thinking, out-of-lex seq (1, 2, 10),
    // large .db blob pointer, RC-4 duplicate inline+pointer, inline user artifact, context.md,
    // merges/*.json + merges/*.yaml
    let sess_a = git_proj_dir.join("sessions/session-pay-refactor");
    write_text(
        &sess_a.join("meta.yaml"),
        &format!(
            "schemaVersion: 1\n\
             id: 11111111-2222-4333-8444-555555555555\n\
             slug: session-pay-refactor\n\
             title: 帮我重构支付与高并发幂等网关\n\
             sourceHarness: antigravity\n\
             sourceConversationId: conv-pay-001\n\
             sourceDevice: {local_device_id}\n\
             codeCommitSha: deadbeefdeadbeefdeadbeefdeadbeefdeadbeef\n\
             codeBranch: feat/payment-v2\n\
             tags:\n\
               - payments\n\
               - migration\n\
               - payments\n\
             createdAt: '2026-11-18T09:00:00Z'\n\
             updatedAt: '2026-11-18T09:30:00Z'\n"
        ),
    );

    // Turns (note sequences 1, 2, 10 to verify numeric sequence sorting rather than string sorting)
    let turn1 = json!({
        "schemaVersion": 1,
        "id": "turn-a-001",
        "sequence": 1,
        "stepIndex": 0,
        "role": "user",
        "type": "message",
        "sourceHarness": "antigravity",
        "sourceDevice": local_device_id,
        "createdAt": "2026-11-18T09:00:01Z",
        "model": null,
        "status": "completed",
        "content": "帮我重构支付结算模块，引入 FastCDC 去重与幂等重试机制。",
        "thinking": null,
        "parentTurnId": null
    });
    let turn2 = json!({
        "schemaVersion": 1,
        "id": "turn-a-002",
        "sequence": 2,
        "stepIndex": 1,
        "role": "assistant",
        "type": "tool_call",
        "sourceHarness": "antigravity",
        "sourceDevice": local_device_id,
        "createdAt": "2026-11-18T09:01:00Z",
        "model": "claude-opus-4",
        "status": "completed",
        "content": "Inspecting payment gateway ledger and FastCDC chunker configuration.",
        "thinking": "Need to check idempotency key persistence before touching ledger writes.",
        "toolCalls": [
            {
                "id": "call_read_1",
                "name": "read_file",
                "arguments": { "path": "src/payments/gateway.rs" },
                "output": { "lines": 240, "ok": true },
                "error": null
            }
        ],
        "usage": {
            "inputTokens": 1200,
            "outputTokens": 350,
            "cacheReadTokens": 800,
            "totalTokens": 2350
        },
        "parentTurnId": "turn-a-001",
        "metadata": { "customTag": "ledger-audit" }
    });
    let turn10 = json!({
        "schemaVersion": 1,
        "id": "turn-a-010",
        "sequence": 10,
        "stepIndex": 2,
        "role": "assistant",
        "type": "message",
        "sourceHarness": "antigravity",
        "sourceDevice": local_device_id,
        "createdAt": "2026-11-18T09:10:00Z",
        "model": "claude-opus-4",
        "status": "completed",
        "content": "已完成支付幂等重构，所有单元测试与 FastCDC 校验全部通过。",
        "thinking": "Double-checked SQLite WAL transaction boundaries.",
        "parentTurnId": "turn-a-002"
    });
    write_text(
        &sess_a.join("turns/0001_mac-studio-4a1b_turna1.json"),
        &serde_json::to_string_pretty(&turn1).unwrap(),
    );
    write_text(
        &sess_a.join("turns/0002_mac-studio-4a1b_turna2.json"),
        &serde_json::to_string_pretty(&turn2).unwrap(),
    );
    write_text(
        &sess_a.join("turns/0010_mac-studio-4a1b_turna10.json"),
        &serde_json::to_string_pretty(&turn10).unwrap(),
    );

    // context.md
    write_text(
        &sess_a.join("context.md"),
        "# 支付网关重构上下文\n\n- 目标：100% 幂等与零丢单\n- FastCDC 块去重已启用\n",
    );

    // Inline user artifact
    write_text(
        &sess_a.join("artifacts/notes/architecture.md"),
        "## Payment Architecture\nIdempotency keys stored in SQLite WAL.\n",
    );

    // Large binary native mirror via .huma-blob.json (> 300 KiB -> multi-chunk FastCDC)
    let native_db_bytes = make_deterministic_db_bytes(0xCAFE_BABE, 360 * 1024);
    let native_db_sha = sha256_hex(&native_db_bytes);
    write_bytes(
        &v1_home
            .join("cache/blobs/sha256")
            .join(&native_db_sha[..2])
            .join(&native_db_sha),
        &native_db_bytes,
    );
    write_text(
        &sess_a.join("artifacts/.huma-native/antigravity/conversation.db.huma-blob.json"),
        &serde_json::to_string_pretty(&json!({
            "schemaVersion": 1,
            "type": "huma-blob-pointer",
            "sha256": native_db_sha,
            "sizeBytes": native_db_bytes.len(),
            "mimeType": "application/x-sqlite3",
            "originalFilename": ".huma-native/antigravity/conversation.db",
            "storageKey": format!("blobs/sha256/{}/{}", &native_db_sha[..2], native_db_sha)
        }))
        .unwrap(),
    );

    // RC-4 duplicate edge case: BOTH stale inline file AND `.huma-blob.json` exist!
    let rc4_fresh_bytes = b"FRESH_RC4_BLOB_POINTER_CONTENT_VERSION_2_AUTHORITATIVE".to_vec();
    let rc4_fresh_sha = sha256_hex(&rc4_fresh_bytes);
    write_bytes(
        &v1_home
            .join("cache/blobs/sha256")
            .join(&rc4_fresh_sha[..2])
            .join(&rc4_fresh_sha),
        &rc4_fresh_bytes,
    );
    // Stale inline duplicate that MUST be skipped per RC-4
    write_bytes(
        &sess_a.join("artifacts/diagrams/flow.bin"),
        b"STALE_INLINE_DUPLICATE_MUST_BE_SKIPPED",
    );
    write_text(
        &sess_a.join("artifacts/diagrams/flow.bin.huma-blob.json"),
        &serde_json::to_string_pretty(&json!({
            "schemaVersion": 1,
            "type": "huma-blob-pointer",
            "sha256": rc4_fresh_sha,
            "sizeBytes": rc4_fresh_bytes.len(),
            "mimeType": "application/octet-stream",
            "originalFilename": "diagrams/flow.bin",
            "storageKey": format!("blobs/sha256/{}/{}", &rc4_fresh_sha[..2], rc4_fresh_sha)
        }))
        .unwrap(),
    );

    // merges/*.json AND merges/*.yaml
    write_text(
        &sess_a.join("merges/merge-001.json"),
        &serde_json::to_string_pretty(&json!({
            "schemaVersion": 1,
            "id": "merge-001",
            "mergedAt": "2026-11-18T09:25:00Z",
            "baseCommit": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "oursBranch": "main",
            "oursCommit": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            "theirsBranch": "feat/payment-v2",
            "theirsCommit": "cccccccccccccccccccccccccccccccccccccccc",
            "strategy": "semantic-llm",
            "llmProvider": "anthropic",
            "conflictsResolved": [
                {
                    "topic": "retry-backoff",
                    "resolution": "Combined exponential backoff with jitter",
                    "chosenSide": "synthesized"
                }
            ],
            "summary": "Merged concurrent payment gateway refactor branches"
        }))
        .unwrap(),
    );
    write_text(
        &sess_a.join("merges/merge-002.yaml"),
        "schemaVersion: 1\n\
         id: merge-002\n\
         mergedAt: '2026-11-18T09:28:00Z'\n\
         baseCommit: bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\n\
         oursBranch: main\n\
         oursCommit: dddddddddddddddddddddddddddddddddddddddd\n\
         theirsBranch: hotfix/idempotency\n\
         theirsCommit: eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee\n\
         strategy: structural\n\
         llmProvider: null\n\
         conflictsResolved: []\n\
         summary: Structural merge of idempotency hotfix\n",
    );

    // Session B: remote device, pure-Chinese title, NO sourceConversationId, MISSING cached blob!
    let sess_b = git_proj_dir.join("sessions/session-login-timeout");
    write_text(
        &sess_b.join("meta.yaml"),
        &format!(
            "schemaVersion: 1\n\
             id: 22222222-3333-4444-8555-666666666666\n\
             slug: session-login-timeout\n\
             title: 排查登录超时问题\n\
             sourceHarness: claude-code\n\
             sourceConversationId: null\n\
             sourceDevice: {remote_device_id}\n\
             tags:\n\
               - incident\n\
             createdAt: '2026-11-19T14:00:00Z'\n\
             updatedAt: '2026-11-19T14:15:00Z'\n"
        ),
    );
    write_text(
        &sess_b.join("turns/0001_linux_t1.json"),
        &serde_json::to_string_pretty(&json!({
            "schemaVersion": 1,
            "id": "turn-b-001",
            "sequence": 1,
            "role": "user",
            "type": "message",
            "sourceHarness": "claude-code",
            "sourceDevice": remote_device_id,
            "createdAt": "2026-11-19T14:00:10Z",
            "content": "线上 OAuth 登录超时告警飙升，帮我定位连接池阻塞。",
            "parentTurnId": null
        }))
        .unwrap(),
    );
    let missing_blob_sha = sha256_hex(b"not-present-in-local-v1-cache-bytes");
    write_text(
        &sess_b.join("artifacts/.huma-native/claude-code/state.db.huma-blob.json"),
        &serde_json::to_string_pretty(&json!({
            "schemaVersion": 1,
            "type": "huma-blob-pointer",
            "sha256": missing_blob_sha,
            "sizeBytes": 4_194_304,
            "mimeType": "application/x-sqlite3",
            "originalFilename": ".huma-native/claude-code/state.db",
            "storageKey": format!("blobs/sha256/{}/{}", &missing_blob_sha[..2], missing_blob_sha)
        }))
        .unwrap(),
    );

    // -----------------------------------------------------------------------
    // Project 2: _global (tests legacy HUMACMP1 + HUMAENC1 cached blobs!)
    // -----------------------------------------------------------------------
    let global_proj_dir = v1_home.join("repo/projects/_global");
    write_text(
        &global_proj_dir.join("project.yaml"),
        "schemaVersion: 1\n\
         fingerprint: _global\n\
         name: Global Sessions\n\
         kind: global\n\
         gitRootCommit: null\n\
         gitRemoteUrl: null\n\
         harnesses:\n\
           - codex\n\
         createdAt: '2026-10-01T00:00:00Z'\n\
         updatedAt: '2026-11-20T00:00:00Z'\n",
    );

    let sess_c = global_proj_dir.join("sessions/legacy-encoded-blobs");
    write_text(
        &sess_c.join("meta.yaml"),
        &format!(
            "schemaVersion: 1\n\
             id: 33333333-4444-4555-8666-777777777777\n\
             slug: legacy-encoded-blobs\n\
             title: Global Legacy Encoded Archive\n\
             sourceHarness: codex\n\
             sourceConversationId: conv-global-77\n\
             sourceDevice: {local_device_id}\n\
             tags: []\n\
             createdAt: '2026-11-17T12:00:00Z'\n\
             updatedAt: '2026-11-17T12:10:00Z'\n"
        ),
    );
    write_text(
        &sess_c.join("turns/0001_mac_t1.json"),
        &serde_json::to_string_pretty(&json!({
            "schemaVersion": 1,
            "id": "turn-c-001",
            "sequence": 1,
            "role": "user",
            "type": "message",
            "sourceHarness": "codex",
            "sourceDevice": local_device_id,
            "createdAt": "2026-11-17T12:00:05Z",
            "content": "Verify HUMACMP1 and HUMAENC1 decoding during v1 migration.",
            "parentTurnId": null
        }))
        .unwrap(),
    );

    // HUMACMP1-gzip cached blob
    let compressed_blob_bytes =
        b"HUMACMP1_PLAINTEXT_PAYLOAD_REPEATED_DATA_".repeat(128);
    let compressed_sha = sha256_hex(&compressed_blob_bytes);
    write_bytes(
        &v1_home
            .join("cache/blobs/sha256")
            .join(&compressed_sha[..2])
            .join(&compressed_sha),
        &encode_legacy_humacmp1_gzip(&compressed_blob_bytes),
    );
    write_text(
        &sess_c.join("artifacts/logs/compressed.txt.huma-blob.json"),
        &serde_json::to_string_pretty(&json!({
            "schemaVersion": 1,
            "type": "huma-blob-pointer",
            "sha256": compressed_sha,
            "sizeBytes": compressed_blob_bytes.len(),
            "mimeType": "text/plain",
            "originalFilename": "logs/compressed.txt",
            "storageKey": format!("blobs/sha256/{}/{}", &compressed_sha[..2], compressed_sha)
        }))
        .unwrap(),
    );

    // HUMAENC1(HUMACMP1-gzip) encrypted cached blob
    let encrypted_blob_bytes = make_deterministic_db_bytes(0xDEAF_BEEF, 96 * 1024);
    let encrypted_sha = sha256_hex(&encrypted_blob_bytes);
    write_bytes(
        &v1_home
            .join("cache/blobs/sha256")
            .join(&encrypted_sha[..2])
            .join(&encrypted_sha),
        &encode_legacy_humaenc1_passphrase(&encrypted_blob_bytes, &legacy_passphrase),
    );
    write_text(
        &sess_c.join("artifacts/.huma-native/codex/rollout.db.huma-blob.json"),
        &serde_json::to_string_pretty(&json!({
            "schemaVersion": 1,
            "type": "huma-blob-pointer",
            "sha256": encrypted_sha,
            "sizeBytes": encrypted_blob_bytes.len(),
            "mimeType": "application/x-sqlite3",
            "originalFilename": ".huma-native/codex/rollout.db",
            "storageKey": format!("blobs/sha256/{}/{}", &encrypted_sha[..2], encrypted_sha)
        }))
        .unwrap(),
    );

    // -----------------------------------------------------------------------
    // Project 3: dir-fedcba9876543210 (sequential fallback parent chaining)
    // -----------------------------------------------------------------------
    let dir_proj_dir = v1_home.join("repo/projects").join(&dir_project_id);
    write_text(
        &dir_proj_dir.join("project.yaml"),
        "schemaVersion: 1\n\
         fingerprint: dir-fedcba9876543210\n\
         name: scratch-scripts\n\
         kind: directory\n\
         gitRootCommit: null\n\
         gitRemoteUrl: null\n\
         harnesses:\n\
           - pi\n\
         createdAt: '2026-11-10T08:00:00Z'\n\
         updatedAt: '2026-11-10T08:30:00Z'\n",
    );
    let sess_d = dir_proj_dir.join("sessions/sequential-chain");
    write_text(
        &sess_d.join("meta.yaml"),
        &format!(
            "schemaVersion: 1\n\
             id: 44444444-5555-4666-8777-888888888888\n\
             slug: sequential-chain\n\
             title: Directory Sequential Chain\n\
             sourceHarness: pi\n\
             sourceConversationId: null\n\
             sourceDevice: {local_device_id}\n\
             tags:\n\
               - scripts\n\
             createdAt: '2026-11-10T08:05:00Z'\n\
             updatedAt: '2026-11-10T08:20:00Z'\n"
        ),
    );
    write_text(
        &sess_d.join("turns/0001_mac_d1.json"),
        &serde_json::to_string_pretty(&json!({
            "schemaVersion": 1,
            "id": "turn-d-001",
            "sequence": 1,
            "role": "user",
            "sourceHarness": "pi",
            "sourceDevice": local_device_id,
            "createdAt": "2026-11-10T08:05:01Z",
            "content": "First sequential turn without explicit parentTurnId."
        }))
        .unwrap(),
    );
    write_text(
        &sess_d.join("turns/0002_mac_d2.json"),
        &serde_json::to_string_pretty(&json!({
            "schemaVersion": 1,
            "id": "turn-d-002",
            "sequence": 2,
            "role": "assistant",
            "sourceHarness": "pi",
            "sourceDevice": local_device_id,
            "createdAt": "2026-11-10T08:06:01Z",
            "content": "Second sequential turn chained automatically onto turn-d-001."
        }))
        .unwrap(),
    );

    SyntheticV1RepoFixture {
        local_device_id,
        git_project_id,
        dir_project_id,
        native_db_bytes,
        rc4_fresh_bytes,
        compressed_blob_bytes,
        encrypted_blob_bytes,
        legacy_passphrase,
        missing_blob_sha,
    }
}

// ---------------------------------------------------------------------------
// Test 1: Zero-Git Idempotent v1 -> v2 Migration (§8.1 & §9)
// ---------------------------------------------------------------------------

#[test]
fn acceptance_v1_to_v2_migration_is_lossless_idempotent_read_only_and_searchable() {
    let tmp = tempfile::tempdir().unwrap();
    let v1_home = tmp.path().join("v1-huma");
    let v2_home = tmp.path().join("v2-huma");
    let fixture = build_realistic_v1_home(&v1_home);

    // Snapshot every single file & SHA-256 in v1_home BEFORE migration.
    let v1_before = snapshot_tree_digests(&v1_home);
    assert!(!v1_before.is_empty());

    let db = V2Database::open(v2_home.join("index.db")).unwrap();
    let cas = LocalCasStore::open(&v2_home).unwrap();

    // Without legacy_decryption_secret, encountering HUMAENC1 cached blob must report Crypto error.
    let err_no_secret = migrate_v1_repo(
        &v1_home,
        &v2_home,
        &db,
        &cas,
        &MigrationOptions::default(),
        |_| {},
    )
    .unwrap_err();
    assert!(
        matches!(err_no_secret, CoreError::Crypto(_)),
        "expected Crypto error without legacy decryption secret, got {err_no_secret:?}"
    );

    // Re-open clean DB/CAS for canonical double-run idempotency test.
    let v2_home_clean = tmp.path().join("v2-huma-clean");
    let db = V2Database::open(v2_home_clean.join("index.db")).unwrap();
    let cas = LocalCasStore::open(&v2_home_clean).unwrap();
    let opts = MigrationOptions {
        legacy_decryption_secret: Some(fixture.legacy_passphrase.clone()),
        ..Default::default()
    };

    // === RUN 1 ===
    let mut progress_events: Vec<MigrationProgress> = Vec::new();
    let report1 = migrate_v1_repo(&v1_home, &v2_home_clean, &db, &cas, &opts, |p| {
        progress_events.push(p);
    })
    .unwrap();
    let counts_after_run1 = db_table_counts(&db);

    // Verify progress callback lifecycle.
    assert_eq!(
        progress_events.first().map(|p| p.phase),
        Some(MigrationPhase::ReadingConfig)
    );
    assert_eq!(
        progress_events.last().map(|p| p.phase),
        Some(MigrationPhase::Completed)
    );
    assert_eq!(progress_events.last().unwrap().projects_completed, 3);
    assert_eq!(progress_events.last().unwrap().sessions_completed, 4);

    // Verify v1 == v2 counts across projects, sessions, turns, artifacts, merges, RC-4, missing blobs.
    assert_eq!(report1.v1_project_count, 3);
    assert_eq!(report1.v2_project_count, 3);
    assert_eq!(report1.v1_session_count, 4);
    assert_eq!(report1.v2_session_count, 4);
    assert_eq!(report1.v1_turn_count, 7); // 3 (sess A) + 1 (sess B) + 1 (sess C) + 2 (sess D)
    assert_eq!(report1.v2_turn_count, 7);
    // Logical artifacts: sess A (notes/arch.md + conv.db + RC-4 flow.bin + context.md = 4)
    // + sess B (missing state.db = 1) + sess C (compressed.txt + rollout.db = 2) = 7
    assert_eq!(report1.v1_artifact_count, 7);
    assert_eq!(report1.v2_artifact_count, 7);
    assert_eq!(report1.context_files_migrated, 1);
    assert_eq!(report1.merges_migrated, 2);
    assert_eq!(report1.rc4_duplicates_skipped, 1);
    assert!(report1.chunks_written_new > 0);
    assert_eq!(report1.missing_blobs.len(), 1);
    assert_eq!(
        report1.missing_blobs[0].sha256.as_str(),
        fixture.missing_blob_sha
    );

    // === RUN 2 (IDEMPOTENCY VERIFICATION) ===
    let report2 = migrate_v1_repo(&v1_home, &v2_home_clean, &db, &cas, &opts, |_| {}).unwrap();
    let counts_after_run2 = db_table_counts(&db);

    // 100% identical SQLite row counts across EVERY table (zero duplicate sessions/heads/turns/chunks/outbox!).
    assert_eq!(counts_after_run1, counts_after_run2);
    assert_eq!(counts_after_run2["projects"], 3);
    assert_eq!(counts_after_run2["sessions"], 4);
    assert_eq!(counts_after_run2["session_heads"], 4);
    assert_eq!(counts_after_run2["turns"], 7);
    assert_eq!(counts_after_run2["snapshots"], 4);
    assert_eq!(counts_after_run2["snapshot_artifacts"], 7);

    // 100% identical manifest checksums, session IDs, snapshot hashes, pack hashes, and counts!
    assert_eq!(report2.v1_project_count, report1.v1_project_count);
    assert_eq!(report2.v2_project_count, report1.v2_project_count);
    assert_eq!(report2.v1_session_count, report1.v1_session_count);
    assert_eq!(report2.v2_session_count, report1.v2_session_count);
    assert_eq!(report2.v1_turn_count, report1.v1_turn_count);
    assert_eq!(report2.v2_turn_count, report1.v2_turn_count);
    assert_eq!(report2.v1_artifact_count, report1.v1_artifact_count);
    assert_eq!(report2.v2_artifact_count, report1.v2_artifact_count);
    assert_eq!(report2.merges_migrated, report1.merges_migrated);
    assert_eq!(report2.rc4_duplicates_skipped, report1.rc4_duplicates_skipped);
    assert_eq!(report2.missing_blobs, report1.missing_blobs);
    assert_eq!(report2.sessions, report1.sessions);
    assert_eq!(
        report2.manifest_checksum_sha256,
        report1.manifest_checksum_sha256
    );
    // Run 2 wrote ZERO brand-new chunks!
    assert_eq!(report2.chunks_written_new, 0);

    // Verify original v1_home directory is 100% UNTOUCHED!
    let v1_after = snapshot_tree_digests(&v1_home);
    assert_eq!(v1_before, v1_after);

    // Verify `.migrated-from-v1.json`, `migrated-config.json`, and `device-paths.json` in v2_home!
    let persisted_report_raw =
        fs::read_to_string(v2_home_clean.join(MIGRATION_REPORT_FILENAME)).unwrap();
    let persisted_report: MigrationReport = serde_json::from_str(&persisted_report_raw).unwrap();
    assert_eq!(persisted_report, report2);

    let persisted_cfg_raw =
        fs::read_to_string(v2_home_clean.join(MIGRATED_CONFIG_FILENAME)).unwrap();
    let persisted_cfg: MigratedConfigSummary = serde_json::from_str(&persisted_cfg_raw).unwrap();
    assert!(persisted_cfg.source_config_found);
    assert_eq!(persisted_cfg.device_id, fixture.local_device_id);
    assert!(persisted_cfg.device_paths_copied);
    assert!(persisted_cfg.remotes.contains_key("r2-primary"));
    assert!(persisted_cfg.harnesses["antigravity"].enabled);
    assert!(!persisted_cfg.harnesses["cursor"].enabled);
    assert_eq!(
        fs::read(v2_home_clean.join(DEVICE_PATHS_FILENAME)).unwrap(),
        fs::read(v1_home.join(DEVICE_PATHS_FILENAME)).unwrap()
    );

    // Verify Session A (Chinese title, turns in numeric seq 1->2->10, RC-4, native mirror, merges, tags, binding)
    let sess_a_manifest = report2
        .sessions
        .iter()
        .find(|s| s.v1_session_slug == "session-pay-refactor")
        .unwrap();
    assert!(sess_a_manifest.has_native_mirror);
    assert!(sess_a_manifest.native_mirror_hydrated);
    assert_eq!(sess_a_manifest.merge_count, 2);

    let hydrated_a =
        hydrate_head_snapshot(&db, &cas, sess_a_manifest.session_id, &sess_a_manifest.head_id)
            .unwrap();
    assert_eq!(hydrated_a.turns.len(), 3);
    assert_eq!(hydrated_a.turns[0].seq_hint, 1);
    assert_eq!(hydrated_a.turns[1].seq_hint, 2);
    assert_eq!(hydrated_a.turns[2].seq_hint, 10);
    // Verify causal parent chain reconstructed accurately
    assert!(hydrated_a.turns[0].parent_turn_ids.is_empty());
    assert_eq!(
        hydrated_a.turns[1].parent_turn_ids,
        vec![hydrated_a.turns[0].turn_hash.clone()]
    );
    assert_eq!(
        hydrated_a.turns[2].parent_turn_ids,
        vec![hydrated_a.turns[1].turn_hash.clone()]
    );
    // Verify thinking, tool calls, and token usage preserved via HPACK1 enrichment
    assert_eq!(
        hydrated_a.turns[1].thinking.as_deref(),
        Some("Need to check idempotency key persistence before touching ledger writes.")
    );
    assert_eq!(hydrated_a.turns[1].tool_calls.len(), 1);
    assert_eq!(hydrated_a.turns[1].tool_calls[0].name, "read_file");
    assert_eq!(
        hydrated_a.turns[1]
            .usage
            .as_ref()
            .and_then(|u| u.input_tokens),
        Some(1200)
    );
    // Verify exact byte-for-byte native mirror `.db` and RC-4 resolved artifact
    let db_art = hydrated_a
        .artifacts
        .iter()
        .find(|a| a.relative_path == ".huma-native/antigravity/conversation.db")
        .unwrap();
    assert_eq!(db_art.artifact_kind, ArtifactKind::NativeMirror);
    assert_eq!(db_art.bytes, fixture.native_db_bytes);

    let rc4_art = hydrated_a
        .artifacts
        .iter()
        .find(|a| a.relative_path == "diagrams/flow.bin")
        .unwrap();
    assert_eq!(rc4_art.bytes, fixture.rc4_fresh_bytes);

    // Verify context.md hydrated
    assert!(hydrated_a
        .context_markdown
        .as_deref()
        .unwrap()
        .contains("支付网关重构上下文"));

    // Verify merge records preserved in HPACK1 as SynthesizeNote entries
    let pack_entries = cas
        .read_pack(sess_a_manifest.pack_hash.as_str())
        .unwrap()
        .unwrap();
    let merge_notes: Vec<_> = pack_entries
        .iter()
        .filter(|e| e.kind == PackEntryKind::SynthesizeNote)
        .collect();
    assert_eq!(merge_notes.len(), 2);

    // Verify tags imported into OR-Set deduplicated
    assert_eq!(
        db.list_active_session_tags(sess_a_manifest.session_id)
            .unwrap(),
        vec!["migration", "payments"]
    );

    // Verify local_head_bindings created for local-device session A, NOT for remote-device session B
    let binding_a = db
        .find_binding(HarnessId::Antigravity, "conv-pay-001")
        .unwrap()
        .expect("local device session A must be bound");
    assert_eq!(binding_a.session_id, sess_a_manifest.session_id);
    assert_eq!(binding_a.head_id, sess_a_manifest.head_id);

    // Verify Session B (missing blob -> native_mirror_hydrated = 0, chunk_hashes_json = "[]")
    let sess_b_manifest = report2
        .sessions
        .iter()
        .find(|s| s.v1_session_slug == "session-login-timeout")
        .unwrap();
    assert!(sess_b_manifest.has_native_mirror);
    assert!(!sess_b_manifest.native_mirror_hydrated);
    let head_b = db
        .get_head(sess_b_manifest.session_id, &sess_b_manifest.head_id)
        .unwrap()
        .unwrap();
    assert!(head_b.has_native_mirror);
    assert!(!head_b.native_mirror_hydrated);
    let snap_b = db
        .get_snapshot(&sess_b_manifest.snapshot_hash)
        .unwrap()
        .unwrap();
    assert_eq!(snap_b.artifacts.len(), 1);
    assert!(snap_b.artifacts[0].chunk_hashes.is_empty());
    assert_eq!(
        snap_b.artifacts[0].content_sha256.as_str(),
        fixture.missing_blob_sha
    );
    assert!(db
        .list_bindings_for_session(sess_b_manifest.session_id)
        .unwrap()
        .is_empty());

    // Verify Session C (HUMACMP1 + HUMAENC1 legacy decoded bytes match plaintext byte-for-byte!)
    let sess_c_manifest = report2
        .sessions
        .iter()
        .find(|s| s.v1_session_slug == "legacy-encoded-blobs")
        .unwrap();
    let hydrated_c =
        hydrate_head_snapshot(&db, &cas, sess_c_manifest.session_id, &sess_c_manifest.head_id)
            .unwrap();
    let cmp_art = hydrated_c
        .artifacts
        .iter()
        .find(|a| a.relative_path == "logs/compressed.txt")
        .unwrap();
    assert_eq!(cmp_art.bytes, fixture.compressed_blob_bytes);
    let enc_art = hydrated_c
        .artifacts
        .iter()
        .find(|a| a.relative_path == ".huma-native/codex/rollout.db")
        .unwrap();
    assert_eq!(enc_art.bytes, fixture.encrypted_blob_bytes);

    // Verify Session D (dir-* project, sequential causal parent chaining when parentTurnId omitted)
    let sess_d_manifest = report2
        .sessions
        .iter()
        .find(|s| s.v1_session_slug == "sequential-chain")
        .unwrap();
    assert_eq!(sess_d_manifest.project_id.as_str(), fixture.dir_project_id);
    let chain_d = db
        .get_head_turn_chain(sess_d_manifest.session_id, &sess_d_manifest.head_id)
        .unwrap();
    assert_eq!(chain_d.len(), 2);
    assert_eq!(chain_d[1].parent_turn_ids, vec![chain_d[0].turn_hash.clone()]);

    // Verify FTS5 search finds migrated Chinese AND English turns & sessions immediately!
    let zh_pay = db.search_sessions_and_turns("重构支付", 10).unwrap();
    assert!(zh_pay.used_fts5);
    assert_eq!(zh_pay.sessions.len(), 1);
    assert_eq!(zh_pay.sessions[0].session_id, sess_a_manifest.session_id);
    assert!(!zh_pay.turns.is_empty());

    let zh_short_login = db.search_sessions_and_turns("登录", 10).unwrap();
    assert!(!zh_short_login.used_fts5);
    assert_eq!(zh_short_login.sessions.len(), 1);
    assert_eq!(
        zh_short_login.sessions[0].session_id,
        sess_b_manifest.session_id
    );
    assert!(!zh_short_login.turns.is_empty());

    let en_fastcdc = db.search_sessions_and_turns("FastCDC", 10).unwrap();
    assert!(en_fastcdc.used_fts5);
    assert!(en_fastcdc.turns.len() >= 2);

    // Bonus: export the migrated repo to git layout (including Session B's missing blob -> graceful .unhydrated.json!)
    let export_out = tmp.path().join("exported-from-migrated");
    let export_report =
        export_to_git_layout(&db, &cas, &ExportGitOptions::all(&export_out)).unwrap();
    assert_eq!(export_report.projects_exported, 3);
    assert_eq!(export_report.sessions_exported, 4);
    assert_eq!(export_report.heads_exported, 4);
    assert_eq!(export_report.turns_exported, 7);
    assert_eq!(export_report.context_files_exported, 1);
    // 6 hydrated non-context artifacts + 1 unhydrated missing blob = 7
    assert_eq!(export_report.artifacts_exported, 5);
    assert_eq!(export_report.skipped_unhydrated_artifacts.len(), 1);
    let skipped = &export_report.skipped_unhydrated_artifacts[0];
    assert_eq!(skipped.content_sha256.as_str(), fixture.missing_blob_sha);
    assert!(skipped.marker_path.is_file());
    let marker: UnhydratedArtifactMarker =
        serde_json::from_str(&fs::read_to_string(&skipped.marker_path).unwrap()).unwrap();
    assert_eq!(marker.status, "unhydrated");
    assert_eq!(marker.content_sha256.as_str(), fixture.missing_blob_sha);

    let _ = fixture.git_project_id;
}

// ---------------------------------------------------------------------------
// Test 2: Multi-Head `export_to_git_layout` Isolation & Unhydrated Markers (§8.2)
// ---------------------------------------------------------------------------

#[test]
fn acceptance_export_to_git_layout_isolates_diverged_multi_head_chains_and_artifacts() {
    let tmp = tempfile::tempdir().unwrap();
    let db = V2Database::open(tmp.path().join("index.db")).unwrap();
    let cas = LocalCasStore::open(tmp.path().join("cas")).unwrap();
    let clock = HlcClock::for_device("pc-1-mac");
    let dlp = DefaultDlpScanner::new();
    let policy = DlpPolicy::enterprise_default();

    let proj = ProjectIdentity {
        project_id: ProjectId::new("git-aaaabbbbccccdddd").unwrap(),
        name: "checkout-service".to_string(),
        kind: ProjectKind::Git,
        root_path: Some("/workspace/checkout-service".to_string()),
        git_root_commit: Some("1234567890abcdef1234567890abcdef12345678".to_string()),
        git_remote_url: Some("github.com/acme/checkout-service".to_string()),
        raw_git_remote_url: Some("git@github.com:acme/checkout-service.git".to_string()),
        code_commit_sha: None,
        code_branch: Some("main".to_string()),
    };

    // Common prefix turns (shared by both heads) + Head 1 exclusive turns
    let shared_turn_0 = IngestTurn {
        step_index: Some(0),
        role: TurnRole::User,
        turn_type: TurnType::Message,
        content: "Shared prefix turn 0: design distributed lock.".to_string(),
        thinking: None,
        tool_calls: Vec::new(),
        model: None,
        status: TurnStatus::Completed,
        usage: None,
        code_provenance: None,
        created_at: "2026-12-01T10:00:00Z".to_string(),
        metadata: None,
    };
    let shared_turn_1 = IngestTurn {
        step_index: Some(1),
        role: TurnRole::Assistant,
        turn_type: TurnType::Message,
        content: "Shared prefix turn 1: outlining lease renewal options.".to_string(),
        thinking: Some("Compare Redis vs SQLite lease tables.".to_string()),
        tool_calls: vec![ToolCall {
            id: Some("tc-shared-1".to_string()),
            name: "grep_search".to_string(),
            arguments: Some(json!({"query": "acquire_lease"})),
            output: Some(json!({"matches": 3})),
            error: None,
        }],
        model: Some("claude-opus-4".to_string()),
        status: TurnStatus::Completed,
        usage: None,
        code_provenance: None,
        created_at: "2026-12-01T10:01:00Z".to_string(),
        metadata: None,
    };

    let db_head_1 = make_real_sqlite_bytes(&[
        ("user", "Head 1 Redis implementation"),
        ("assistant", "Head 1 exclusive binary database payload A"),
    ]);
    let req_base = IngestRequest {
        device_id: "pc-1-mac".to_string(),
        harness: HarnessId::Antigravity,
        conversation_id: Some("conv-multihead-42".to_string()),
        title: "Distributed Lock Multi-Head Session".to_string(),
        project_identity_override: Some(proj.clone()),
        tags: vec!["concurrency".to_string(), "multi-head".to_string()],
        created_at: "2026-12-01T10:00:00Z".to_string(),
        updated_at: "2026-12-01T10:02:00Z".to_string(),
        turns: vec![shared_turn_0.clone(), shared_turn_1.clone()],
        artifacts: vec![
            IngestArtifact {
                relative_path: ".huma-native/antigravity/conversation.db".to_string(),
                artifact_kind: ArtifactKind::NativeMirror,
                bytes: db_head_1.clone(),
                mime_type: Some("application/x-sqlite3".to_string()),
            },
            IngestArtifact {
                relative_path: "design/plan.md".to_string(),
                artifact_kind: ArtifactKind::User,
                bytes: b"Head 1 plan: Redis Redlock approach\n".to_vec(),
                mime_type: Some("text/markdown".to_string()),
            },
        ],
        context_markdown: Some("# Context Head 1\nBranch A: Redis Redlock\n".to_string()),
        snapshot_kind: SnapshotKind::HeadLatest,
        ..Default::default()
    };
    let out_base = ingest_exported_session(&req_base, &db, &cas, &clock, &dlp, &policy).unwrap();
    let session_id = out_base.session_id;
    let head1_id = out_base.head_id.clone();

    // Fork into Head 2 (cross-harness handoff to Claude Code on pc-2-linux)
    let fork_outcome = create_explicit_fork(
        &ExplicitForkRequest {
            session_id,
            source_head_id: head1_id.clone(),
            target_device_id: "pc-2-linux".to_string(),
            target_owner_actor_id: None,
            target_harness: HarnessId::ClaudeCode,
            branch_name: Some("sqlite-alt".to_string()),
            fork_reason: ForkReason::CrossHarnessHandoff,
            target_conversation_id: Some("claude-fork-conv-42".to_string()),
            bind_locally: true,
            created_at: Some("2026-12-01T10:03:00Z".to_string()),
        },
        &db,
        &cas,
        &clock,
    )
    .unwrap();
    let head2_id = fork_outcome.head.head_id.clone();

    // Advance Head 1 with Head-1-ONLY turns & updated `.db` A
    let db_head_1_v2 = make_real_sqlite_bytes(&[
        ("user", "Head 1 Redis implementation v2"),
        ("assistant", "FINAL_HEAD_1_ONLY_SQLITE_BYTES"),
    ]);
    let req_h1_cont = IngestRequest {
        device_id: "pc-1-mac".to_string(),
        harness: HarnessId::Antigravity,
        conversation_id: Some("conv-multihead-42".to_string()),
        title: "Distributed Lock Multi-Head Session".to_string(),
        project_identity_override: Some(proj.clone()),
        created_at: "2026-12-01T10:00:00Z".to_string(),
        updated_at: "2026-12-01T10:05:00Z".to_string(),
        turns: vec![
            shared_turn_0,
            shared_turn_1,
            IngestTurn {
                step_index: Some(2),
                role: TurnRole::User,
                turn_type: TurnType::Message,
                content: "HEAD_1_EXCLUSIVE_TURN_A: benchmark Redis Lua script.".to_string(),
                thinking: None,
                tool_calls: Vec::new(),
                model: None,
                status: TurnStatus::Completed,
                usage: None,
                code_provenance: None,
                created_at: "2026-12-01T10:04:00Z".to_string(),
                metadata: None,
            },
            IngestTurn {
                step_index: Some(3),
                role: TurnRole::Assistant,
                turn_type: TurnType::Message,
                content: "HEAD_1_EXCLUSIVE_TURN_B: Redis latency 0.8ms p99.".to_string(),
                thinking: Some("Head 1 reasoning only".to_string()),
                tool_calls: Vec::new(),
                model: Some("claude-opus-4".to_string()),
                status: TurnStatus::Completed,
                usage: None,
                code_provenance: None,
                created_at: "2026-12-01T10:05:00Z".to_string(),
                metadata: None,
            },
        ],
        artifacts: vec![
            IngestArtifact {
                relative_path: ".huma-native/antigravity/conversation.db".to_string(),
                artifact_kind: ArtifactKind::NativeMirror,
                bytes: db_head_1_v2.clone(),
                mime_type: Some("application/x-sqlite3".to_string()),
            },
            IngestArtifact {
                relative_path: "design/plan.md".to_string(),
                artifact_kind: ArtifactKind::User,
                bytes: b"Head 1 final plan: Redis Lua lock\n".to_vec(),
                mime_type: Some("text/markdown".to_string()),
            },
        ],
        context_markdown: Some("# Context Head 1 Final\nRedis Lua lock chosen.\n".to_string()),
        snapshot_kind: SnapshotKind::HeadLatest,
        ..Default::default()
    };
    let out_h1 = ingest_exported_session(&req_h1_cont, &db, &cas, &clock, &dlp, &policy).unwrap();
    assert_eq!(out_h1.head_id, head1_id);

    // Advance Head 2 with Head-2-ONLY turns & distinct `.db` B
    let db_head_2 = make_real_sqlite_bytes(&[
        ("user", "Head 2 SQLite WAL lease table"),
        ("assistant", "FINAL_HEAD_2_ONLY_SQLITE_BYTES"),
    ]);
    let req_h2_cont = IngestRequest {
        device_id: "pc-2-linux".to_string(),
        harness: HarnessId::ClaudeCode,
        conversation_id: Some("claude-fork-conv-42".to_string()),
        title: "Distributed Lock Multi-Head Session".to_string(),
        project_identity_override: Some(proj.clone()),
        created_at: "2026-12-01T10:00:00Z".to_string(),
        updated_at: "2026-12-01T10:06:00Z".to_string(),
        turns: vec![IngestTurn {
            step_index: Some(0),
            role: TurnRole::User,
            turn_type: TurnType::Message,
            content: "HEAD_2_EXCLUSIVE_TURN_X: implement SQLite WAL lease fallback.".to_string(),
            thinking: None,
            tool_calls: Vec::new(),
            model: None,
            status: TurnStatus::Completed,
            usage: None,
            code_provenance: None,
            created_at: "2026-12-01T10:06:00Z".to_string(),
            metadata: None,
        }],
        artifacts: vec![
            IngestArtifact {
                relative_path: ".huma-native/claude-code/conversation.db".to_string(),
                artifact_kind: ArtifactKind::NativeMirror,
                bytes: db_head_2.clone(),
                mime_type: Some("application/x-sqlite3".to_string()),
            },
            IngestArtifact {
                relative_path: "design/sqlite-alt.md".to_string(),
                artifact_kind: ArtifactKind::User,
                bytes: b"Head 2 final plan: zero-dependency SQLite WAL lease\n".to_vec(),
                mime_type: Some("text/markdown".to_string()),
            },
        ],
        context_markdown: Some("# Context Head 2 Final\nSQLite WAL lease chosen.\n".to_string()),
        snapshot_kind: SnapshotKind::HeadLatest,
        ..Default::default()
    };
    let out_h2 = ingest_exported_session(&req_h2_cont, &db, &cas, &clock, &dlp, &policy).unwrap();
    assert_eq!(out_h2.session_id, session_id);
    assert_eq!(out_h2.head_id, head2_id);

    // Export this single multi-head session to a clean git-layout directory!
    let out_dir = tmp.path().join("git-export-multihead");
    let export_report = export_to_git_layout(
        &db,
        &cas,
        &ExportGitOptions::for_session(&out_dir, session_id),
    )
    .unwrap();

    assert_eq!(export_report.projects_exported, 1);
    assert_eq!(export_report.sessions_exported, 1);
    assert_eq!(export_report.heads_exported, 2);
    assert_eq!(export_report.turns_exported, 4 + 3); // Head 1 has 4 turns; Head 2 has 2 shared + 1 exclusive = 3 turns
    assert_eq!(export_report.context_files_exported, 2);
    assert_eq!(export_report.artifacts_exported, 4);
    assert!(export_report.skipped_unhydrated_artifacts.is_empty());

    // Validate project.yaml
    let proj_yaml_path = out_dir.join("git-aaaabbbbccccdddd/project.yaml");
    let proj_yaml: ExportedProjectYaml =
        serde_yaml::from_str(&fs::read_to_string(&proj_yaml_path).unwrap()).unwrap();
    assert_eq!(proj_yaml.project_id, proj.project_id);
    assert_eq!(proj_yaml.name, "checkout-service");

    // Validate session meta.yaml lists BOTH heads with sanitized dir names
    let loc = &export_report.exported_sessions[0];
    let meta_yaml: ExportedSessionMetaYaml =
        serde_yaml::from_str(&fs::read_to_string(loc.session_dir.join("meta.yaml")).unwrap())
            .unwrap();
    assert_eq!(meta_yaml.session_id, session_id);
    assert_eq!(meta_yaml.heads.len(), 2);
    assert_eq!(meta_yaml.tags, vec!["concurrency", "multi-head"]);

    let h1_dir = &loc.head_dirs[&head1_id];
    let h2_dir = &loc.head_dirs[&head2_id];
    assert_eq!(
        h1_dir.file_name().unwrap().to_string_lossy(),
        sanitize_head_id(&head1_id)
    );
    assert_eq!(
        h2_dir.file_name().unwrap().to_string_lossy(),
        sanitize_head_id(&head2_id)
    );

    // Strictly verify Head 1 turn chain: 4 turns, ZERO Head 2 turns!
    let read_turns = |dir: &Path| -> Vec<(String, TurnObject)> {
        let mut entries: Vec<_> = fs::read_dir(dir.join("turns"))
            .unwrap()
            .map(|e| e.unwrap())
            .collect();
        entries.sort_by_key(|e| e.file_name());
        entries
            .into_iter()
            .map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                let turn: TurnObject =
                    serde_json::from_str(&fs::read_to_string(e.path()).unwrap()).unwrap();
                (name, turn)
            })
            .collect()
    };

    let h1_turns = read_turns(h1_dir);
    assert_eq!(h1_turns.len(), 4);
    assert!(h1_turns[0].0.starts_with("0001_"));
    assert!(h1_turns[3].0.starts_with("0004_"));
    assert!(h1_turns.iter().any(|(_, t)| t.content.contains("HEAD_1_EXCLUSIVE_TURN_A")));
    assert!(h1_turns.iter().any(|(_, t)| t.content.contains("HEAD_1_EXCLUSIVE_TURN_B")));
    assert!(!h1_turns.iter().any(|(_, t)| t.content.contains("HEAD_2_EXCLUSIVE_TURN_X")));
    assert_eq!(h1_turns[1].1.tool_calls.len(), 1);
    assert_eq!(h1_turns[3].1.thinking.as_deref(), Some("Head 1 reasoning only"));

    // Strictly verify Head 2 turn chain: 3 turns (shared 0, shared 1, exclusive X), ZERO Head 1 exclusive turns!
    let h2_turns = read_turns(h2_dir);
    assert_eq!(h2_turns.len(), 3);
    assert!(h2_turns[0].0.starts_with("0001_"));
    assert!(h2_turns[2].0.starts_with("0003_"));
    assert_eq!(h2_turns[0].1.turn_hash, h1_turns[0].1.turn_hash);
    assert_eq!(h2_turns[1].1.turn_hash, h1_turns[1].1.turn_hash);
    assert!(h2_turns[2].1.content.contains("HEAD_2_EXCLUSIVE_TURN_X"));
    assert!(!h2_turns.iter().any(|(_, t)| t.content.contains("HEAD_1_EXCLUSIVE")));

    // Verify exact byte-for-byte artifacts & context.md on BOTH heads!
    assert_eq!(
        fs::read(h1_dir.join("artifacts/.huma-native/antigravity/conversation.db")).unwrap(),
        db_head_1_v2
    );
    assert_eq!(
        fs::read(h2_dir.join("artifacts/.huma-native/claude-code/conversation.db")).unwrap(),
        db_head_2
    );
    assert_eq!(
        fs::read_to_string(h1_dir.join("context.md")).unwrap(),
        "# Context Head 1 Final\nRedis Lua lock chosen.\n"
    );
    assert_eq!(
        fs::read_to_string(h2_dir.join("context.md")).unwrap(),
        "# Context Head 2 Final\nSQLite WAL lease chosen.\n"
    );

    // Simulate missing local CAS chunk for Head 2's `.db` -> export must write `.unhydrated.json` instead of crashing!
    let snap_h2 = db.get_snapshot(&out_h2.snapshot_hash).unwrap().unwrap();
    let db_art_h2 = snap_h2
        .artifacts
        .iter()
        .find(|a| a.relative_path == ".huma-native/claude-code/conversation.db")
        .unwrap();
    let missing_chunk_hash = db_art_h2.chunk_hashes[0].clone();
    fs::remove_file(cas.chunk_path(missing_chunk_hash.as_str()).unwrap()).unwrap();

    let out_dir_lazy = tmp.path().join("git-export-lazy");
    let lazy_report = export_to_git_layout(
        &db,
        &cas,
        &ExportGitOptions::for_project(&out_dir_lazy, proj.project_id),
    )
    .unwrap();
    assert_eq!(lazy_report.skipped_unhydrated_artifacts.len(), 1);
    let unhydrated = &lazy_report.skipped_unhydrated_artifacts[0];
    assert_eq!(unhydrated.head_id, head2_id);
    assert_eq!(unhydrated.missing_chunk_hashes, vec![missing_chunk_hash]);
    assert!(unhydrated.marker_path.is_file());
    let marker: UnhydratedArtifactMarker =
        serde_json::from_str(&fs::read_to_string(&unhydrated.marker_path).unwrap()).unwrap();
    assert_eq!(marker.status, "unhydrated");
    // Head 1's `.db` STILL exported intact!
    let h1_lazy_dir = &lazy_report.exported_sessions[0].head_dirs[&head1_id];
    assert_eq!(
        fs::read(h1_lazy_dir.join("artifacts/.huma-native/antigravity/conversation.db")).unwrap(),
        db_head_1_v2
    );
}

// ---------------------------------------------------------------------------
// Test 3: End-to-End `huma-core` Integration:
//   DefaultDlpScanner + ingest_exported_session + CAS + DB + HWAL1 +
//   HUMAENC2 (Argon2id + X25519) + Replay + export_to_git_layout
// ---------------------------------------------------------------------------

#[tokio::test]
async fn e2e_dlp_ingest_cas_hwal_humaenc2_replay_and_git_export() {
    let tmp = tempfile::tempdir().unwrap();
    let db_tx = V2Database::open(tmp.path().join("tx.db")).unwrap();
    let cas_tx = LocalCasStore::open(tmp.path().join("cas-tx")).unwrap();
    let clock_tx = HlcClock::for_device("pc-sender");

    let db_rx = V2Database::open(tmp.path().join("rx.db")).unwrap();
    let cas_rx = LocalCasStore::open(tmp.path().join("cas-rx")).unwrap();
    let clock_rx = HlcClock::for_device("pc-receiver");

    let dlp = DefaultDlpScanner::new();
    let enterprise_policy = DlpPolicy::enterprise_default();

    let aws_secret = "AKIAIOSFODNN7EXAMPLE";
    let gh_secret = ["ghp", "_0123456789abcdefghijklmnopqrstuvwxyz"].concat();

    let proj = ProjectIdentity {
        project_id: ProjectId::new("git-9988776655443322").unwrap(),
        name: "enterprise-core".to_string(),
        kind: ProjectKind::Git,
        root_path: Some("/workspace/enterprise-core".to_string()),
        git_root_commit: Some("fedcba9876543210fedcba9876543210fedcba98".to_string()),
        git_remote_url: Some("github.com/acme/enterprise-core".to_string()),
        raw_git_remote_url: Some("git@github.com:acme/enterprise-core.git".to_string()),
        code_commit_sha: None,
        code_branch: Some("main".to_string()),
    };

    // Build a secret-tainted SQLite `.db` (must be Stripped by enterprise DLP) + clean user artifact.
    let tainted_db = make_real_sqlite_bytes(&[
        ("user", &format!("my token is {gh_secret}")),
        ("assistant", "ok"),
    ]);
    let clean_notes = b"# Release Checklist\nAll integration checks green.\n".to_vec();

    let ingest_req = IngestRequest {
        device_id: "pc-sender".to_string(),
        harness: HarnessId::Antigravity,
        conversation_id: Some("conv-e2e-secure-1".to_string()),
        title: "Enterprise Secure Pipeline".to_string(),
        project_identity_override: Some(proj.clone()),
        tags: vec!["security".to_string(), "e2e".to_string()],
        created_at: "2026-12-03T09:00:00Z".to_string(),
        updated_at: "2026-12-03T09:05:00Z".to_string(),
        turns: vec![IngestTurn {
            step_index: Some(0),
            role: TurnRole::User,
            turn_type: TurnType::Message,
            content: format!(
                "Deploy failed with AWS_ACCESS_KEY_ID={aws_secret} and token={gh_secret}"
            ),
            thinking: Some(format!("Check credential {aws_secret} rotation")),
            tool_calls: Vec::new(),
            model: Some("claude-opus-4".to_string()),
            status: TurnStatus::Completed,
            usage: None,
            code_provenance: None,
            created_at: "2026-12-03T09:01:00Z".to_string(),
            metadata: None,
        }],
        artifacts: vec![
            IngestArtifact {
                relative_path: ".huma-native/antigravity/conversation.db".to_string(),
                artifact_kind: ArtifactKind::NativeMirror,
                bytes: tainted_db,
                mime_type: Some("application/x-sqlite3".to_string()),
            },
            IngestArtifact {
                relative_path: "docs/checklist.md".to_string(),
                artifact_kind: ArtifactKind::User,
                bytes: clean_notes.clone(),
                mime_type: Some("text/markdown".to_string()),
            },
        ],
        context_markdown: Some(format!("Context note referencing {gh_secret}")),
        snapshot_kind: SnapshotKind::HeadLatest,
        ..Default::default()
    };

    // 1. Pre-ingestion DLP + CAS + SQLite + Outbox
    let outcome = ingest_exported_session(
        &ingest_req,
        &db_tx,
        &cas_tx,
        &clock_tx,
        &dlp,
        &enterprise_policy,
    )
    .unwrap();
    assert!(outcome.native_mirror_redacted);
    assert!(!outcome.native_mirror_captured);
    assert!(outcome.dlp_findings_count >= 3);

    // Zero raw secret leakage in SQLite or FTS5!
    let stored_turn = db_tx
        .get_turn(outcome.tip_turn_hash.as_ref().unwrap())
        .unwrap()
        .unwrap();
    assert!(!stored_turn.content.contains(aws_secret));
    assert!(!stored_turn.content.contains(&gh_secret));
    assert!(stored_turn.content.contains(RULE_AWS_ACCESS_KEY_ID));
    assert!(stored_turn.content.contains(RULE_GITHUB_TOKEN));
    assert!(db_tx
        .search_sessions_and_turns(aws_secret, 10)
        .unwrap()
        .turns
        .is_empty());

    // 2. Drain HWAL1 + encrypt HWAL1, HPACK1, and HCHK1 wire objects using HUMAENC2!
    let batch = drain_and_mark_outbox_to_hwal(&db_tx, "pc-sender", "r2-e2ee", 100)
        .unwrap()
        .expect("outbox batch");
    let hwal_wire = serialize_hwal_segment(&batch.segment).unwrap();

    // Test BOTH PassphraseKeyProvider (Argon2id fast test config) and X25519KeyProvider!
    let fast_argon2 = Argon2Config::fast_for_tests();
    let pass_provider =
        PassphraseKeyProvider::with_config("vault-master-passphrase", fast_argon2).unwrap();
    let scope = KeyScope::Project(proj.project_id.clone());
    let pass_dek = pass_provider.active_dek(&scope).await.unwrap();

    let alice_id = X25519Identity::generate("alice@acme.io");
    let bob_id = X25519Identity::generate("bob@acme.io");
    let x25519_provider = X25519KeyProvider::new(
        alice_id.clone(),
        vec![alice_id.to_recipient(), bob_id.to_recipient()],
    )
    .unwrap();
    let x25519_dek = x25519_provider.active_dek(&scope).await.unwrap();

    // Encrypt HWAL1 with PassphraseKeyProvider (Zstd inner compression = true)
    let encrypted_hwal = encrypt_humaenc2(&hwal_wire, &pass_dek, true).unwrap();

    // Tampering with a single bit of encrypted HWAL1 MUST fail AES-GCM authentication!
    let mut tampered = encrypted_hwal.clone();
    let last_idx = tampered.len() - 1;
    tampered[last_idx] ^= 0x01;
    assert!(decrypt_humaenc2(&tampered, &pass_provider).await.is_err());

    // Encrypt HPACK1 & all HCHK1 wire payloads with X25519 multi-recipient provider, then
    // decrypt on receiver side as Bob (using Bob's X25519 identity + exported VaultKeyMeta)!
    let bob_provider = X25519KeyProvider::from_key_metas(
        bob_id,
        vec![alice_id.to_recipient()],
        x25519_provider.export_key_metas(),
    )
    .unwrap();

    for ev in &batch.segment.events {
        if let HwalEventPayload::HeadAdvance {
            pack_hash,
            required_chunks,
            ..
        } = &ev.payload
        {
            let pack_wire = cas_tx.read_pack_wire(pack_hash.as_str()).unwrap().unwrap();
            let enc_pack = encrypt_humaenc2(&pack_wire, &x25519_dek, false).unwrap();
            let dec_pack = decrypt_humaenc2(&enc_pack, &bob_provider).await.unwrap();
            cas_rx.put_pack_wire(pack_hash.as_str(), &dec_pack).unwrap();

            for ch in required_chunks {
                let chunk_wire = cas_tx.read_chunk_wire(ch.as_str()).unwrap().unwrap();
                let enc_chunk = encrypt_humaenc2(&chunk_wire, &x25519_dek, false).unwrap();
                let dec_chunk = decrypt_humaenc2(&enc_chunk, &bob_provider).await.unwrap();
                cas_rx.put_chunk_wire(ch.as_str(), &dec_chunk).unwrap();
            }
        }
    }

    // 3. Decrypt HWAL1 on receiver & replay into db_rx + cas_rx
    let dec_hwal = decrypt_humaenc2(&encrypted_hwal, &pass_provider)
        .await
        .unwrap();
    let rx_segment = deserialize_hwal_segment(&dec_hwal).unwrap();
    let apply_report =
        apply_hwal_segment_with_cas(&db_rx, &rx_segment, &clock_rx, Some(&cas_rx)).unwrap();
    assert_eq!(apply_report.projects_upserted, 1);
    assert_eq!(apply_report.sessions_upserted, 1);
    assert_eq!(apply_report.heads_advanced, 1);
    assert_eq!(apply_report.turns_indexed_from_packs, 1);

    // 4. Export receiver's synced DB + CAS via export_to_git_layout and verify end-to-end fidelity!
    let rx_export_dir = tmp.path().join("rx-git-export");
    let rx_export = export_to_git_layout(
        &db_rx,
        &cas_rx,
        &ExportGitOptions::for_session(&rx_export_dir, outcome.session_id),
    )
    .unwrap();
    assert_eq!(rx_export.projects_exported, 1);
    assert_eq!(rx_export.sessions_exported, 1);
    assert_eq!(rx_export.heads_exported, 1);
    assert_eq!(rx_export.turns_exported, 1);
    assert_eq!(rx_export.artifacts_exported, 1); // clean docs/checklist.md
    assert_eq!(rx_export.context_files_exported, 1);
    assert_eq!(rx_export.skipped_unhydrated_artifacts.len(), 1); // stripped native mirror

    let rx_head_dir = &rx_export.exported_sessions[0].head_dirs[&outcome.head_id];
    assert_eq!(
        fs::read(rx_head_dir.join("artifacts/docs/checklist.md")).unwrap(),
        clean_notes
    );

    // Stripped native mirror produced a clean `.unhydrated.json` with `status == "stripped_by_policy"`
    let stripped_marker_path = &rx_export.skipped_unhydrated_artifacts[0].marker_path;
    let stripped_marker: UnhydratedArtifactMarker =
        serde_json::from_str(&fs::read_to_string(stripped_marker_path).unwrap()).unwrap();
    assert_eq!(stripped_marker.status, "stripped_by_policy");
    assert_eq!(stripped_marker.dlp_status, DlpStatus::StrippedByPolicy);

    // Exported turn JSON and context.md MUST have ZERO raw secrets!
    let exported_ctx = fs::read_to_string(rx_head_dir.join("context.md")).unwrap();
    assert!(!exported_ctx.contains(&gh_secret));
    assert!(exported_ctx.contains(RULE_GITHUB_TOKEN));

    let turn_files: Vec<_> = fs::read_dir(rx_head_dir.join("turns"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(turn_files.len(), 1);
    let turn_json_str = fs::read_to_string(&turn_files[0]).unwrap();
    assert!(!turn_json_str.contains(aws_secret));
    assert!(!turn_json_str.contains(&gh_secret));
    let exported_turn: TurnObject = serde_json::from_str(&turn_json_str).unwrap();
    assert!(exported_turn
        .thinking
        .as_deref()
        .unwrap()
        .contains(RULE_AWS_ACCESS_KEY_ID));
    assert!(!exported_turn.thinking.as_deref().unwrap().contains(aws_secret));

    // Verify receiver's FTS5 search works on replayed session!
    let hits = db_rx.search_sessions_and_turns("Enterprise", 10).unwrap();
    assert_eq!(hits.sessions.len(), 1);
    assert_eq!(hits.sessions[0].session_id, outcome.session_id);
}

// ---------------------------------------------------------------------------
// Test 4: Export pure-Chinese colliding slug sessions & head_id filtering
// ---------------------------------------------------------------------------

#[test]
fn export_handles_same_window_pure_chinese_sessions_without_dir_collision() {
    let tmp = tempfile::tempdir().unwrap();
    let db = V2Database::open(tmp.path().join("index.db")).unwrap();
    let cas = LocalCasStore::open(tmp.path().join("cas")).unwrap();
    let clock = HlcClock::for_device("pc-1");
    let dlp = DefaultDlpScanner::new();
    let policy = DlpPolicy::enterprise_default();

    let proj = ProjectIdentity {
        project_id: ProjectId::new("git-5555666677778888").unwrap(),
        name: "cn-app".to_string(),
        kind: ProjectKind::Git,
        root_path: None,
        git_root_commit: None,
        git_remote_url: None,
        raw_git_remote_url: None,
        code_commit_sha: None,
        code_branch: None,
    };

    let s1 = ingest_exported_session(
        &IngestRequest {
            device_id: "pc-1".to_string(),
            harness: HarnessId::Antigravity,
            conversation_id: None,
            title: "帮我重构支付".to_string(),
            project_identity_override: Some(proj.clone()),
            turns: vec![IngestTurn {
                step_index: Some(0),
                role: TurnRole::User,
                turn_type: TurnType::Message,
                content: "第一条纯中文会话".to_string(),
                thinking: None,
                tool_calls: Vec::new(),
                model: None,
                status: TurnStatus::Completed,
                usage: None,
                code_provenance: None,
                created_at: "2026-12-03T10:00:00Z".to_string(),
                metadata: None,
            }],
            ..Default::default()
        },
        &db,
        &cas,
        &clock,
        &dlp,
        &policy,
    )
    .unwrap();

    let s2 = ingest_exported_session(
        &IngestRequest {
            device_id: "pc-1".to_string(),
            harness: HarnessId::Antigravity,
            conversation_id: None,
            title: "排查登录超时".to_string(),
            project_identity_override: Some(proj.clone()),
            turns: vec![IngestTurn {
                step_index: Some(0),
                role: TurnRole::User,
                turn_type: TurnType::Message,
                content: "第二条纯中文会话".to_string(),
                thinking: None,
                tool_calls: Vec::new(),
                model: None,
                status: TurnStatus::Completed,
                usage: None,
                code_provenance: None,
                created_at: "2026-12-03T10:00:01Z".to_string(),
                metadata: None,
            }],
            ..Default::default()
        },
        &db,
        &cas,
        &clock,
        &dlp,
        &policy,
    )
    .unwrap();

    // Both sessions were created in the same second and share display_slug == "session" AND short_id8()!
    assert_ne!(s1.session_id, s2.session_id);
    assert_eq!(s1.session_id.short_id8(), s2.session_id.short_id8());

    let out_dir = tmp.path().join("cn-export");
    let report = export_to_git_layout(
        &db,
        &cas,
        &ExportGitOptions::for_project(&out_dir, proj.project_id),
    )
    .unwrap();

    assert_eq!(report.sessions_exported, 2);
    assert_eq!(report.turns_exported, 2);
    assert_ne!(
        report.exported_sessions[0].session_dir,
        report.exported_sessions[1].session_dir
    );

    // Both meta.yaml files exist independently with their distinct titles intact.
    let titles: Vec<String> = report
        .exported_sessions
        .iter()
        .map(|loc| {
            let meta: ExportedSessionMetaYaml = serde_yaml::from_str(
                &fs::read_to_string(loc.session_dir.join("meta.yaml")).unwrap(),
            )
            .unwrap();
            meta.title
        })
        .collect();
    assert!(titles.contains(&"帮我重构支付".to_string()));
    assert!(titles.contains(&"排查登录超时".to_string()));

    // Verify single-head filtering & nonexistent project/session error handling.
    let nonexistent_err = export_to_git_layout(
        &db,
        &cas,
        &ExportGitOptions::for_session(tmp.path().join("missing"), SessionId::new_random_v7()),
    )
    .unwrap_err();
    assert!(matches!(nonexistent_err, CoreError::NotFound { .. }));

    let mut head_filtered = ExportGitOptions::for_session(tmp.path().join("filtered"), s1.session_id);
    head_filtered.head_id = Some(HeadId::new("pc-other", HarnessId::Codex, "none"));
    let filtered_report = export_to_git_layout(&db, &cas, &head_filtered).unwrap();
    assert_eq!(filtered_report.sessions_exported, 1);
    assert_eq!(filtered_report.heads_exported, 0);
}

// ---------------------------------------------------------------------------
// Test 5 (P1-2 Regression): Hydrating Migrated Session with Missing v1 Blob
// ---------------------------------------------------------------------------

#[test]
fn regression_hydrate_migrated_missing_v1_blob_returns_missing_object_or_unhydrated_never_corrupt() {
    let tmp = tempfile::tempdir().unwrap();
    let v1_home = tmp.path().join("v1-huma");
    let v2_home = tmp.path().join("v2-huma");
    let fixture = build_realistic_v1_home(&v1_home);

    let db = V2Database::open(v2_home.join("index.db")).unwrap();
    let cas = LocalCasStore::open(&v2_home).unwrap();
    let opts = MigrationOptions {
        legacy_decryption_secret: Some(fixture.legacy_passphrase.clone()),
        ..Default::default()
    };

    let report = migrate_v1_repo(&v1_home, &v2_home, &db, &cas, &opts, |_| {}).unwrap();
    let sess_b = report
        .sessions
        .iter()
        .find(|s| s.v1_session_slug == "session-login-timeout")
        .expect("Session B with missing cached v1 blob must be present");

    // 1. Strict mode (`allow_unhydrated_chunks: false`) MUST return MissingObject, NEVER CasCorrupt!
    let strict_err = hydrate_head_snapshot_with_options(
        &db,
        &cas,
        sess_b.session_id,
        &sess_b.head_id,
        HydrateOptions {
            allow_unhydrated_chunks: false,
        },
    )
    .unwrap_err();
    match strict_err {
        CoreError::MissingObject { kind, hash } => {
            assert_eq!(kind, "blob");
            assert_eq!(hash, fixture.missing_blob_sha);
        }
        other => panic!("expected CoreError::MissingObject, got {other:?}"),
    }

    // Default `hydrate_head_snapshot` also returns MissingObject.
    let default_err =
        hydrate_head_snapshot(&db, &cas, sess_b.session_id, &sess_b.head_id).unwrap_err();
    assert!(matches!(
        default_err,
        CoreError::MissingObject { kind: "blob", .. }
    ));

    // 2. Lazy mode (`allow_unhydrated_chunks: true`) MUST succeed with `hydrated: false` & empty bytes!
    let lazy = hydrate_head_snapshot_with_options(
        &db,
        &cas,
        sess_b.session_id,
        &sess_b.head_id,
        HydrateOptions {
            allow_unhydrated_chunks: true,
        },
    )
    .unwrap();
    assert_eq!(lazy.turns.len(), 1);
    assert_eq!(lazy.artifacts.len(), 1);
    let art = &lazy.artifacts[0];
    assert_eq!(art.relative_path, ".huma-native/claude-code/state.db");
    assert_eq!(art.artifact_kind, ArtifactKind::NativeMirror);
    assert_eq!(art.content_sha256.as_str(), fixture.missing_blob_sha);
    assert_eq!(art.size_bytes, 4_194_304);
    assert_eq!(art.dlp_status, DlpStatus::Clean);
    assert!(!art.hydrated);
    assert!(art.bytes.is_empty());
    assert!(art.missing_chunks.is_empty());

    // 3. Replaying Session B's HWAL1 onto a fresh DB with CAS MUST keep `native_mirror_hydrated == false`!
    let db_rx = V2Database::open(tmp.path().join("rx.db")).unwrap();
    let cas_rx = LocalCasStore::open(tmp.path().join("cas-rx")).unwrap();
    let clock_rx = HlcClock::for_device("pc-rx");
    let batch = drain_and_mark_outbox_to_hwal(&db, &fixture.local_device_id, "r2", 500)
        .unwrap()
        .expect("migrated outbox batch");
    for ev in &batch.segment.events {
        if let HwalEventPayload::HeadAdvance {
            pack_hash,
            required_chunks,
            ..
        } = &ev.payload
        {
            if let Some(pack_wire) = cas.read_pack_wire(pack_hash.as_str()).unwrap() {
                cas_rx.put_pack_wire(pack_hash.as_str(), &pack_wire).unwrap();
            }
            for ch in required_chunks {
                if let Some(chunk_wire) = cas.read_chunk_wire(ch.as_str()).unwrap() {
                    cas_rx.put_chunk_wire(ch.as_str(), &chunk_wire).unwrap();
                }
            }
        }
    }
    apply_hwal_segment_with_cas(&db_rx, &batch.segment, &clock_rx, Some(&cas_rx)).unwrap();
    let rx_head_b = db_rx
        .get_head(sess_b.session_id, &sess_b.head_id)
        .unwrap()
        .unwrap();
    assert!(rx_head_b.has_native_mirror);
    assert!(!rx_head_b.native_mirror_hydrated);

    // 4. Sanity check: genuinely empty 0-byte artifact still hydrates cleanly in strict mode.
    let clock_tx = HlcClock::for_device("pc-empty");
    let dlp = DefaultDlpScanner::new();
    let policy = DlpPolicy::enterprise_default();
    let empty_out = ingest_exported_session(
        &IngestRequest {
            device_id: "pc-empty".to_string(),
            harness: HarnessId::Manual,
            conversation_id: Some("conv-empty-file".to_string()),
            title: "Empty Artifact Check".to_string(),
            project_identity_override: Some(ProjectIdentity {
                project_id: ProjectId::new("git-1234123412341234").unwrap(),
                name: "empty-check".to_string(),
                kind: ProjectKind::Git,
                root_path: None,
                git_root_commit: None,
                git_remote_url: None,
                raw_git_remote_url: None,
                code_commit_sha: None,
                code_branch: None,
            }),
            turns: vec![IngestTurn {
                step_index: Some(0),
                role: TurnRole::User,
                turn_type: TurnType::Message,
                content: "Empty file attached".to_string(),
                thinking: None,
                tool_calls: Vec::new(),
                model: None,
                status: TurnStatus::Completed,
                usage: None,
                code_provenance: None,
                created_at: "2026-12-03T11:00:00Z".to_string(),
                metadata: None,
            }],
            artifacts: vec![IngestArtifact {
                relative_path: "notes/empty.txt".to_string(),
                artifact_kind: ArtifactKind::User,
                bytes: Vec::new(),
                mime_type: Some("text/plain".to_string()),
            }],
            ..Default::default()
        },
        &db,
        &cas,
        &clock_tx,
        &dlp,
        &policy,
    )
    .unwrap();
    let hydrated_empty =
        hydrate_head_snapshot(&db, &cas, empty_out.session_id, &empty_out.head_id).unwrap();
    assert_eq!(hydrated_empty.artifacts.len(), 1);
    assert!(hydrated_empty.artifacts[0].hydrated);
    assert!(hydrated_empty.artifacts[0].bytes.is_empty());
    assert_eq!(hydrated_empty.artifacts[0].size_bytes, 0);
}

// ---------------------------------------------------------------------------
// Test 6 (P2-1 Regression): DLP on TurnObject.metadata & Redacted Title Audit/Event
// ---------------------------------------------------------------------------

#[test]
fn regression_dlp_sanitizes_turn_metadata_in_hpack_and_audits_redacted_title() {
    let tmp = tempfile::tempdir().unwrap();
    let db = V2Database::open(tmp.path().join("index.db")).unwrap();
    let cas = LocalCasStore::open(tmp.path().join("cas")).unwrap();
    let clock = HlcClock::for_device("pc-dlp-p2");
    let dlp = DefaultDlpScanner::new();
    let policy = DlpPolicy::enterprise_default();

    let aws_secret = "AKIAIOSFODNN7EXAMPLE";
    let gh_secret = ["ghp", "_0123456789abcdefghijklmnopqrstuvwxyz"].concat();
    let stripe_secret = ["sk_", "live_", "51HumaTestSecretKey0123456789abcdef"].concat();

    let proj = ProjectIdentity {
        project_id: ProjectId::new("git-deadbeefcafebabe").unwrap(),
        name: "dlp-meta-app".to_string(),
        kind: ProjectKind::Git,
        root_path: Some("/workspace/dlp-meta-app".to_string()),
        git_root_commit: None,
        git_remote_url: None,
        raw_git_remote_url: None,
        code_commit_sha: None,
        code_branch: Some("main".to_string()),
    };

    // Title contains an AWS key; turn content is completely clean, while turn.metadata holds
    // nested secrets inside object values, arrays, and even an object key!
    let outcome = ingest_exported_session(
        &IngestRequest {
            device_id: "pc-dlp-p2".to_string(),
            harness: HarnessId::ClaudeCode,
            conversation_id: Some("conv-dlp-metadata-title".to_string()),
            title: format!("Investigate AWS key {aws_secret} failure"),
            project_identity_override: Some(proj.clone()),
            turns: vec![IngestTurn {
                step_index: Some(0),
                role: TurnRole::Assistant,
                turn_type: TurnType::Message,
                content: "Clean assistant response with no inline secrets.".to_string(),
                thinking: None,
                tool_calls: Vec::new(),
                model: Some("claude-opus-4".to_string()),
                status: TurnStatus::Completed,
                usage: None,
                code_provenance: None,
                created_at: "2026-12-03T11:30:00Z".to_string(),
                metadata: Some(json!({
                    "nativeTurnId": "turn-meta-1",
                    "env": {
                        "GITHUB_TOKEN": &gh_secret,
                        "nestedList": [format!("stripe={stripe_secret}")]
                    },
                    "keyed": {
                        aws_secret: "secret-key-name"
                    }
                })),
            }],
            ..Default::default()
        },
        &db,
        &cas,
        &clock,
        &dlp,
        &policy,
    )
    .unwrap();

    // 1. Title redaction MUST increment dlp_findings_count, record DlpAuditEvent, and emit HumaEvent::DlpTriggered!
    // 1 finding from title (AWS) + 3 distinct rule findings from metadata (GITHUB_TOKEN, STRIPE_LIVE_KEY, AWS_ACCESS_KEY_ID) = 4
    assert_eq!(outcome.dlp_findings_count, 4);

    let stored_session = db.get_session(outcome.session_id).unwrap().unwrap();
    assert!(!stored_session.title.contains(aws_secret));
    assert!(stored_session.title.contains(RULE_AWS_ACCESS_KEY_ID));
    assert!(db
        .search_sessions_and_turns(aws_secret, 10)
        .unwrap()
        .sessions
        .is_empty());

    let audits = db.list_dlp_audit_events(outcome.session_id).unwrap();
    let title_audit = audits
        .iter()
        .find(|e| e.target_ref == "session:title")
        .expect("redacted session title MUST record a DlpAuditEvent");
    assert_eq!(title_audit.target_kind, DlpTargetKind::Turn);
    assert_eq!(title_audit.rule_id, RULE_AWS_ACCESS_KEY_ID);
    assert_eq!(title_audit.action_taken, DlpActionTaken::Redacted);
    assert_eq!(title_audit.match_count, 1);

    let turn_hash_str = outcome.tip_turn_hash.as_ref().unwrap().to_string();
    let turn_audits: Vec<_> = audits
        .iter()
        .filter(|e| e.target_ref == turn_hash_str)
        .collect();
    assert_eq!(turn_audits.len(), 3);
    assert!(turn_audits
        .iter()
        .any(|e| e.rule_id == RULE_GITHUB_TOKEN && e.action_taken == DlpActionTaken::Redacted));
    assert!(turn_audits
        .iter()
        .any(|e| e.rule_id == RULE_STRIPE_LIVE_KEY && e.action_taken == DlpActionTaken::Redacted));
    assert!(turn_audits
        .iter()
        .any(|e| e.rule_id == RULE_AWS_ACCESS_KEY_ID && e.action_taken == DlpActionTaken::Redacted));

    // Must emit HumaEvent::DlpTriggered for BOTH the redacted title and the redacted turn metadata!
    let dlp_turn_events: Vec<_> = outcome
        .events
        .iter()
        .filter(|e| {
            matches!(
                e,
                HumaEvent::DlpTriggered {
                    target_kind: DlpTargetKind::Turn,
                    action: DlpActionTaken::Redacted,
                    ..
                }
            )
        })
        .collect();
    assert_eq!(dlp_turn_events.len(), 2);

    // 2. Inspect raw `.hpack` payload directly -> ZERO raw secrets in TurnObject.metadata!
    let pack_entries = cas
        .read_pack(outcome.pack_hash.as_str())
        .unwrap()
        .expect("pack must exist in CAS");
    let turn_pack_entry = pack_entries
        .iter()
        .find(|e| e.kind == PackEntryKind::TurnObject)
        .expect("turn pack entry must exist");
    let raw_pack_turn_json = std::str::from_utf8(&turn_pack_entry.payload).unwrap();
    assert!(!raw_pack_turn_json.contains(&gh_secret));
    assert!(!raw_pack_turn_json.contains(&stripe_secret));
    assert!(!raw_pack_turn_json.contains(aws_secret));
    assert!(raw_pack_turn_json.contains(RULE_GITHUB_TOKEN));
    assert!(raw_pack_turn_json.contains(RULE_STRIPE_LIVE_KEY));
    assert!(raw_pack_turn_json.contains(RULE_AWS_ACCESS_KEY_ID));

    // 3. Hydrated turn reports accurate `dlp_redactions` count and sanitized `metadata`!
    let hydrated = hydrate_head_snapshot(&db, &cas, outcome.session_id, &outcome.head_id).unwrap();
    assert_eq!(hydrated.turns.len(), 1);
    assert_eq!(hydrated.turns[0].dlp_redactions, 3);
    let meta_str = serde_json::to_string(hydrated.turns[0].metadata.as_ref().unwrap()).unwrap();
    assert!(!meta_str.contains(&gh_secret));
    assert!(!meta_str.contains(&stripe_secret));
    assert!(!meta_str.contains(aws_secret));
    assert!(meta_str.contains("turn-meta-1"));

    // 4. Blocking text policy (`block_on_text_match = true`) also blocks secrets inside TurnObject.metadata!
    let mut blocking_policy = DlpPolicy::enterprise_default();
    blocking_policy.block_on_text_match = true;
    let blocked = ingest_exported_session(
        &IngestRequest {
            device_id: "pc-dlp-p2".to_string(),
            harness: HarnessId::ClaudeCode,
            conversation_id: Some("conv-dlp-metadata-blocked".to_string()),
            title: "Clean Title".to_string(),
            project_identity_override: Some(proj),
            turns: vec![IngestTurn {
                step_index: Some(0),
                role: TurnRole::User,
                turn_type: TurnType::Message,
                content: "Clean body".to_string(),
                thinking: None,
                tool_calls: Vec::new(),
                model: None,
                status: TurnStatus::Completed,
                usage: None,
                code_provenance: None,
                created_at: "2026-12-03T11:31:00Z".to_string(),
                metadata: Some(json!({ "leaked": &gh_secret })),
            }],
            ..Default::default()
        },
        &db,
        &cas,
        &clock,
        &dlp,
        &blocking_policy,
    )
    .unwrap_err();
    assert!(matches!(blocked, CoreError::DlpBlocked { .. }));
    assert_eq!(db.count_sessions(None).unwrap(), 1);
}

#[test]
fn migrate_sanitizes_long_device_id_and_ingest_deduplicates_legacy_stepless_turns() {
    let tmp = tempfile::tempdir().unwrap();
    let v1_home = tmp.path().join("v1");
    let v2_home = tmp.path().join("v2");
    let long_device_id = "jontydemacbook-pro-2-cedd"; // 25 chars -> sanitizes to 24 chars ("...-ced")
    let expected_sanitized = "jontydemacbook-pro-2-ced";
    let proj_id = "dir-abcdef0123456789";
    let conv_id = "63e7c517-abad-4d90-ab5d-cb0e39eb218f";

    write_text(
        &v1_home.join("config.json"),
        &serde_json::to_string_pretty(&json!({
            "schemaVersion": 1,
            "deviceId": long_device_id,
            "deviceName": "jontydeMacBook-Pro-2.local",
            "defaultBranch": "main",
            "autoSync": false,
            "harnesses": {
                "workbuddy": { "detected": true, "enabled": true }
            },
            "createdAt": "2026-12-01T00:00:00Z",
            "updatedAt": "2026-12-01T00:00:00Z"
        }))
        .unwrap(),
    );
    write_text(
        &v1_home.join("repo/huma.json"),
        &serde_json::to_string_pretty(&json!({
            "schemaVersion": 1,
            "blobThresholdBytes": 1048576,
            "createdAt": "2026-12-01T00:00:00Z"
        }))
        .unwrap(),
    );
    let proj_dir = v1_home.join("repo/projects").join(proj_id);
    write_text(
        &proj_dir.join("project.yaml"),
        "schemaVersion: 1\n\
         fingerprint: dir-abcdef0123456789\n\
         name: exam-helper\n\
         kind: directory\n\
         harnesses:\n\
           - workbuddy\n\
         createdAt: '2026-12-01T00:00:00Z'\n\
         updatedAt: '2026-12-01T12:55:10Z'\n",
    );
    let sess_dir = proj_dir.join("sessions/wb-sess");
    write_text(
        &sess_dir.join("meta.yaml"),
        &format!(
            "schemaVersion: 1\n\
             id: 99999999-1111-4222-8333-444444444444\n\
             slug: wb-sess\n\
             title: WorkBuddy Legacy Session\n\
             sourceHarness: workbuddy\n\
             sourceConversationId: {conv_id}\n\
             sourceDevice: {long_device_id}\n\
             createdAt: '2026-12-01T12:55:00.000Z'\n\
             updatedAt: '2026-12-01T12:55:09.254Z'\n"
        ),
    );
    write_text(
        &sess_dir.join("turns/0001.json"),
        &serde_json::to_string(&json!({
            "schemaVersion": 1,
            "id": "wb-t1",
            "sequence": 1,
            "role": "user",
            "type": "message",
            "sourceHarness": "workbuddy",
            "sourceDevice": long_device_id,
            "createdAt": "2026-12-01T12:55:00.000Z",
            "status": "completed",
            "content": "Summarize the question"
        }))
        .unwrap(),
    );
    write_text(
        &sess_dir.join("turns/0002.json"),
        &serde_json::to_string(&json!({
            "schemaVersion": 1,
            "id": "wb-t2",
            "sequence": 2,
            "role": "assistant",
            "type": "tool_call",
            "sourceHarness": "workbuddy",
            "sourceDevice": long_device_id,
            "createdAt": "2026-12-01T12:55:09.254Z",
            "model": "deepseek-v4.1-flash",
            "status": "completed",
            "content": "[Tool call: Bash]"
        }))
        .unwrap(),
    );

    let db = V2Database::open(v2_home.join("index.db")).unwrap();
    let cas = LocalCasStore::open(v2_home.join("objects")).unwrap();
    let report = migrate_v1_repo(
        &v1_home,
        &v2_home,
        &db,
        &cas,
        &MigrationOptions::default(),
        |_| {},
    )
    .unwrap();
    assert_eq!(report.sessions.len(), 1);
    let sid = report.sessions[0].session_id;
    let hid = report.sessions[0].head_id.clone();

    // 1. Device ID sanitized consistently across session, head, and migrated turns.
    let session = db.get_session(sid).unwrap().unwrap();
    assert_eq!(session.origin_device_id, expected_sanitized);
    let head = db.get_head(sid, &hid).unwrap().unwrap();
    assert_eq!(head.owner_device_id, expected_sanitized);
    assert!(head.head_id.as_str().starts_with(expected_sanitized));
    let migrated_turns = db.list_turns_for_session(sid).unwrap();
    assert_eq!(migrated_turns.len(), 2);
    assert!(migrated_turns
        .iter()
        .all(|t| t.source_device == expected_sanitized && t.step_index.is_none()));

    // 2. Subsequent v2 live re-export carrying `step_index: Some(n)` (both prefix & shifted
    //    multiset match) must NOT duplicate the 2 migrated turns — only append turn 3!
    let clock = HlcClock::new([0u8; 8], 60_000);
    let dlp = DefaultDlpScanner::new();
    let policy = DlpPolicy::personal_e2ee_default();
    let outcome = ingest_exported_session(
        &IngestRequest {
            device_id: expected_sanitized.to_string(),
            harness: HarnessId::Workbuddy,
            conversation_id: Some(conv_id.to_string()),
            title: "WorkBuddy Legacy Session".to_string(),
            turns: vec![
                IngestTurn {
                    step_index: Some(1),
                    role: TurnRole::User,
                    turn_type: TurnType::Message,
                    content: "Summarize the question".to_string(),
                    thinking: None,
                    tool_calls: Vec::new(),
                    model: None,
                    status: TurnStatus::Completed,
                    usage: None,
                    code_provenance: None,
                    created_at: "2026-12-01T12:55:00.000Z".to_string(),
                    metadata: None,
                },
                IngestTurn {
                    step_index: Some(2),
                    role: TurnRole::Assistant,
                    turn_type: TurnType::ToolCall,
                    content: "[Tool call: Bash]".to_string(),
                    thinking: Some("Extra v2 reasoning field shifting hash".to_string()),
                    tool_calls: Vec::new(),
                    model: Some("deepseek-v4.1-flash".to_string()),
                    status: TurnStatus::Completed,
                    usage: None,
                    code_provenance: None,
                    created_at: "2026-12-01T12:55:09.254Z".to_string(),
                    metadata: None,
                },
                IngestTurn {
                    step_index: Some(3),
                    role: TurnRole::Assistant,
                    turn_type: TurnType::Message,
                    content: "Brand new reply after migration".to_string(),
                    thinking: None,
                    tool_calls: Vec::new(),
                    model: Some("deepseek-v4.1-flash".to_string()),
                    status: TurnStatus::Completed,
                    usage: None,
                    code_provenance: None,
                    created_at: "2026-12-01T12:56:00.000Z".to_string(),
                    metadata: None,
                },
            ],
            ..Default::default()
        },
        &db,
        &cas,
        &clock,
        &dlp,
        &policy,
    )
    .unwrap();
    assert_eq!(outcome.session_id, sid);
    assert_eq!(outcome.turns_deduplicated, 2);
    assert_eq!(outcome.turns_added, 1);
    assert_eq!(db.list_turns_for_session(sid).unwrap().len(), 3);
}
