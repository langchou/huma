//! Huma v2.1.0 Plan C Storage Acceptance Tests:
//! 1. 200-object batch push -> <= 4 cloud PUTs (with `HUMAENC2` E2EE enabled, zero loose `v2/objects/`!)
//! 2. Two-device Pull + TurnBlob Rehydration + Exact HTTP `Range` Lazy Hydration (`get_range`)
//! 3. Backward Compatibility mixing Legacy `v2.0.x` Loose Objects & Plan C `HPAK1` Packfiles
//! 4. LSM L0 -> L1 Packfile Consolidation Compaction + 7-Day Grace-Period Packfile GC + Quota Stats
//! 5. True Byte-Range `ObjectStore::get_range` verification across all 6 backends
//!    (`InMemory`, `Local`, `S3`, `WebDAV`, `GoogleDrive`, and `Rclone` with fallback).

use chrono::{Duration as ChronoDuration, Utc};
use huma_core::cas::LocalCasStore;
use huma_core::crypto::envelope::has_humaenc2_magic;
use huma_core::crypto::providers::{Argon2Config, PassphraseKeyProvider};
use huma_core::db::V2Database;
use huma_core::disagg::TURN_BLOB_TOKEN_PREFIX;
use huma_core::dlp::DefaultDlpScanner;
use huma_core::fingerprint::ProjectIdentity;
use huma_core::hlc::HlcClock;
use huma_core::ids::{HarnessId, ProjectId};
use huma_core::ingest::{
    hydrate_head_snapshot, ingest_exported_session, IngestArtifact, IngestRequest, IngestTurn,
};
use huma_core::model::{
    ArtifactKind, EncTier, KeyScope, ProjectKind, SnapshotKind, TurnRole, TurnStatus, TurnType,
};
use huma_core::packfile::{decode_packfile_index, extract_mirror_entry_slice, PackClass};
use huma_core::traits::{DlpPolicy, KeyProvider};
use huma_storage::mode_a::layout;
use huma_storage::{
    build_quota_report, summarize_remote_storage, CompactOptions, GcOptions, GdriveSpace,
    GoogleDriveConfig, GoogleDriveObjectStore, HydrationMode, InMemoryObjectStore,
    LocalObjectStore, ModeACatalog, ModeASyncEngine, ObjectStore, PushOptions, PutOptions,
    RcloneConfig, RcloneObjectStore, RemoteKind, RemoteQuotaPolicy, S3Config, S3ObjectStore,
    SyncCatalog, VaultEncryptionConfig, WebdavConfig, WebdavObjectStore,
};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn deterministic_pseudo_random_bytes(len: usize, seed: u64) -> Vec<u8> {
    let mut buf = vec![0u8; len];
    let mut state = seed ^ 0x9e37_79b9_7f4a_7c15u64;
    for chunk in buf.chunks_mut(8) {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let bytes = state.to_le_bytes();
        let n = chunk.len();
        chunk.copy_from_slice(&bytes[..n]);
    }
    buf
}

fn make_project(id: &str, name: &str) -> ProjectIdentity {
    ProjectIdentity {
        project_id: ProjectId::new(id).unwrap(),
        name: name.to_string(),
        kind: ProjectKind::Git,
        root_path: None,
        git_root_commit: Some("3333333333333333333333333333333333333333".to_string()),
        git_remote_url: Some(format!("github.com/huma-plan-c/{name}")),
        raw_git_remote_url: None,
        code_commit_sha: None,
        code_branch: None,
    }
}

fn make_turn(step: u64, role: TurnRole, content: impl Into<String>, ts: &str) -> IngestTurn {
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
        created_at: ts.to_string(),
        metadata: None,
    }
}

struct DeviceNode {
    _tmp: TempDir,
    db: V2Database,
    cas: LocalCasStore,
    clock: HlcClock,
    engine: ModeASyncEngine,
}

impl DeviceNode {
    fn new(device_id: &str, store: Arc<dyn ObjectStore>, enc: VaultEncryptionConfig) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let db = V2Database::open(tmp.path().join("index.db")).unwrap();
        let cas = LocalCasStore::open(tmp.path()).unwrap();
        let clock = HlcClock::for_device(device_id);
        let catalog = Arc::new(ModeACatalog::with_encryption(store, enc));
        let engine = ModeASyncEngine::new(catalog);
        Self {
            _tmp: tmp,
            db,
            cas,
            clock,
            engine,
        }
    }
}

// ---------------------------------------------------------------------------
// Test 1: 200-Object Batch Push -> <= 4 Cloud PUTs (with HUMAENC2 E2EE!)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn batch_200_objects_encrypted_packfile_push_uses_at_most_4_puts() {
    let store = Arc::new(InMemoryObjectStore::new());
    let dlp = DefaultDlpScanner::new();
    let policy = DlpPolicy::default();
    let project = make_project("git-2000000000000001", "plan-c-200-obj-e2ee");
    let scope = KeyScope::Vault("plan-c-e2ee-vault".to_string());

    let p1 = Arc::new(
        PassphraseKeyProvider::with_config(
            "plan-c-strong-passphrase",
            Argon2Config::fast_for_tests(),
        )
        .unwrap(),
    );
    let _ = p1.active_dek(&scope).await.unwrap();
    let wrapped = p1.export_key_metas();
    let enc1 = VaultEncryptionConfig::encrypted(
        p1.clone(),
        scope.clone(),
        EncTier::E2eePassphrase,
        Some("plan-c-key".to_string()),
    )
    .with_vault_keys(wrapped);

    let dev_a = DeviceNode::new("dev-a-200", store.clone(), enc1);

    // Part A: Cold empty vault — ingest 100 sessions each with 1 `.hpack` + 1 unique >= 4 KiB
    // disaggregated `TurnBlob` `.hchk` = 200 unique CAS objects!
    let secret_sentinel_text = "TOP_SECRET_PLAN_C_TEXT_SENTINEL_4242";
    for i in 0..100usize {
        let code_body: String = (0..80)
            .map(|line| {
                format!(
                    "pub fn secret_handler_{i:03}_{line:02}() -> &'static str {{ \"{secret_sentinel_text}_{i:03}\" }}\n"
                )
            })
            .collect();
        assert!(code_body.len() > 4096);
        let turn_text = format!("Session #{i:03}:\n```rust\n{code_body}```\nEnd #{i:03}");

        let req = IngestRequest {
            device_id: "dev-a-200".to_string(),
            harness: HarnessId::ClaudeCode,
            conversation_id: Some(format!("conv-text-200-{i:03}")),
            title: format!("Encrypted Text Batch #{i:03}"),
            project_identity_override: Some(project.clone()),
            created_at: format!("2026-12-04T01:{:02}:{:02}Z", i / 60, i % 60),
            updated_at: format!("2026-12-04T01:{:02}:{:02}Z", i / 60, i % 60),
            turns: vec![make_turn(
                0,
                TurnRole::Assistant,
                turn_text,
                &format!("2026-12-04T01:{:02}:{:02}Z", i / 60, i % 60),
            )],
            snapshot_kind: SnapshotKind::HeadLatest,
            ..Default::default()
        };
        ingest_exported_session(&req, &dev_a.db, &dev_a.cas, &dev_a.clock, &dlp, &policy).unwrap();
    }

    let push_a = dev_a
        .engine
        .push_pending(&dev_a.db, &dev_a.cas, "origin", &PushOptions::new("dev-a-200"))
        .await
        .unwrap();
    assert_eq!(push_a.packs_uploaded, 100);
    assert_eq!(push_a.chunks_uploaded, 100);

    let metrics_a = store.metrics();
    assert!(
        metrics_a.puts <= 4,
        "200-object cold push MUST execute <= 4 cloud PUTs (vault.json + text.hpak + .hwal + cursor.json), got {}",
        metrics_a.puts
    );

    // Part B: Warm vault — ingest ANOTHER 100 sessions each with 1 `.hpack` + 1 unique
    // `NativeMirror` `.hchk` = 200 unique objects across BOTH `Text` and `Mirror` packfiles!
    store.reset_metrics();
    let secret_sentinel_mirror = b"CONFIDENTIAL_MIRROR_SENTINEL_8899";
    let mut sample_mirror_outcome = None;
    let mut sample_mirror_bytes = Vec::new();
    for i in 0..100usize {
        let mut mirror = Vec::with_capacity(8192);
        mirror.extend_from_slice(secret_sentinel_mirror);
        mirror.extend_from_slice(&format!("_session_{i:03}_").into_bytes());
        mirror.extend_from_slice(&deterministic_pseudo_random_bytes(4096, 10_000 + i as u64));

        let req = IngestRequest {
            device_id: "dev-a-200".to_string(),
            harness: HarnessId::Antigravity,
            conversation_id: Some(format!("conv-mirror-200-{i:03}")),
            title: format!("Encrypted Mirror Batch #{i:03}"),
            project_identity_override: Some(project.clone()),
            created_at: format!("2026-12-04T02:{:02}:{:02}Z", i / 60, i % 60),
            updated_at: format!("2026-12-04T02:{:02}:{:02}Z", i / 60, i % 60),
            turns: vec![make_turn(
                0,
                TurnRole::User,
                format!("Mirror session #{i:03} with {secret_sentinel_text}"),
                &format!("2026-12-04T02:{:02}:{:02}Z", i / 60, i % 60),
            )],
            artifacts: vec![IngestArtifact {
                relative_path: format!("mirror-{i:03}.bin"),
                artifact_kind: ArtifactKind::NativeMirror,
                bytes: mirror.clone(),
                mime_type: Some("application/octet-stream".to_string()),
            }],
            snapshot_kind: SnapshotKind::HeadLatest,
            ..Default::default()
        };
        let out =
            ingest_exported_session(&req, &dev_a.db, &dev_a.cas, &dev_a.clock, &dlp, &policy)
                .unwrap();
        if i == 42 {
            sample_mirror_outcome = Some(out);
            sample_mirror_bytes = mirror;
        }
    }

    let push_b = dev_a
        .engine
        .push_pending(&dev_a.db, &dev_a.cas, "origin", &PushOptions::new("dev-a-200"))
        .await
        .unwrap();
    assert_eq!(push_b.packs_uploaded, 100);
    assert_eq!(push_b.chunks_uploaded, 100);

    let metrics_b = store.metrics();
    assert!(
        metrics_b.puts <= 4,
        "200-object Text+Mirror wave MUST execute <= 4 cloud PUTs (text.hpak + mirror.hpak + .hwal + cursor.json), got {}",
        metrics_b.puts
    );

    // Zero loose `v2/objects/` files anywhere in remote storage!
    let all_keys = store.all_keys();
    assert!(
        all_keys.iter().all(|k| !k.starts_with("v2/objects/")),
        "zero loose v2/objects/ files allowed in packfiles mode, found: {:?}",
        all_keys
            .iter()
            .filter(|k| k.starts_with("v2/objects/"))
            .collect::<Vec<_>>()
    );

    // Verify EVERY cloud `.hpak` and `.hwal` is `HUMAENC2` ciphertext with zero plaintext leakage!
    let packfile_keys: Vec<String> = all_keys
        .iter()
        .filter(|k| k.starts_with(layout::PACKFILES_PREFIX))
        .cloned()
        .collect();
    assert_eq!(
        packfile_keys.len(),
        3,
        "expected 2 Text .hpak + 1 Mirror .hpak across both 200-object waves, got {packfile_keys:?}"
    );

    for key in &packfile_keys {
        let bytes = store.get(key).await.unwrap().unwrap().bytes;
        assert!(
            !bytes
                .windows(secret_sentinel_text.len())
                .any(|w| w == secret_sentinel_text.as_bytes()),
            "plaintext text sentinel leaked in '{key}'"
        );
        assert!(
            !bytes
                .windows(secret_sentinel_mirror.len())
                .any(|w| w == secret_sentinel_mirror),
            "plaintext mirror sentinel leaked in '{key}'"
        );
        let parsed = layout::parse_packfile_key(key).expect("valid packfile key");
        match parsed.pack_class {
            PackClass::Text => {
                assert!(
                    has_humaenc2_magic(&bytes),
                    "Text packfile '{key}' MUST be wrapped in HUMAENC2 ciphertext"
                );
            }
            PackClass::Mirror => {
                let idx = decode_packfile_index(&bytes).expect("valid Mirror HPAK1 index");
                assert_eq!(idx.entry_count, 100);
                for span in &idx.entries {
                    let slice = extract_mirror_entry_slice(&bytes, span.offset, span.length)
                        .expect("valid Mirror entry slice");
                    assert!(
                        has_humaenc2_magic(&slice),
                        "every Mirror chunk entry in '{key}' MUST be HUMAENC2 ciphertext"
                    );
                }
            }
        }
    }

    // Verify authorized Device B decrypts & pulls all 200 sessions cleanly!
    let manifest = dev_a
        .engine
        .catalog()
        .fetch_vault_manifest()
        .await
        .unwrap()
        .unwrap();
    let p2 = Arc::new(
        PassphraseKeyProvider::with_salt_and_config(
            "plan-c-strong-passphrase",
            p1.salt(),
            Argon2Config::fast_for_tests(),
            manifest.vault_keys.clone(),
        )
        .unwrap(),
    );
    let enc2 = VaultEncryptionConfig::encrypted(p2, scope, EncTier::E2eePassphrase, None);
    let dev_b = DeviceNode::new("dev-b-200", store.clone(), enc2);

    let pull_b = dev_b
        .engine
        .pull_and_apply(
            &dev_b.db,
            &dev_b.cas,
            &dev_b.clock,
            "origin",
            HydrationMode::OnDemand,
        )
        .await
        .unwrap();
    assert_eq!(dev_b.db.count_sessions(None).unwrap(), 200);
    assert_eq!(pull_b.turns_indexed, 200);

    // Also verify encrypted Range lazy hydration of 1 single session (#42) out of 100 in the Mirror .hpak!
    let sample_out = sample_mirror_outcome.unwrap();
    let mirror_key = packfile_keys
        .iter()
        .find(|k| layout::parse_packfile_key(k).is_some_and(|p| p.pack_class == PackClass::Mirror))
        .unwrap()
        .clone();
    store.reset_metrics();
    let hyd = dev_b
        .engine
        .hydrate_head(
            &dev_b.db,
            &dev_b.cas,
            "origin",
            sample_out.session_id,
            &sample_out.head_id,
        )
        .await
        .unwrap();
    assert!(hyd.native_mirror_hydrated);
    assert_eq!(store.full_get_count_for_key(&mirror_key), 0);
    assert_eq!(store.range_get_count_for_key(&mirror_key), 1);
    assert!(
        store.range_bytes_for_key(&mirror_key) * 10 < store.object_size(&mirror_key).unwrap(),
        "encrypted Range hydration of 1/100 mirrors must read <10% of the Mirror .hpak"
    );
    let restored = hydrate_head_snapshot(
        &dev_b.db,
        &dev_b.cas,
        sample_out.session_id,
        &sample_out.head_id,
    )
    .unwrap();
    assert_eq!(restored.artifacts[0].bytes, sample_mirror_bytes);
}

// ---------------------------------------------------------------------------
// Test 2: Two-Device Pull + TurnBlob Rehydration + Exact HTTP Range Hydration
// ---------------------------------------------------------------------------

#[tokio::test]
async fn two_device_pull_turnblob_rehydration_and_exact_range_lazy_hydration() {
    let store = Arc::new(InMemoryObjectStore::new());
    let dlp = DefaultDlpScanner::new();
    let policy = DlpPolicy::default();
    let project = make_project("git-2000000000000002", "plan-c-range-hydration");

    let dev_a = DeviceNode::new("dev-a-range", store.clone(), VaultEncryptionConfig::Plaintext);

    // Build a shared 32+ KiB Rust code block (triggers TurnBlob disaggregation)
    let unique_code_sentinel = "UNIQUE_32K_DISAGG_KERNEL_SENTINEL_OMEGA_99";
    let mut shared_code_block = String::new();
    shared_code_block.push_str(&format!("// Sentinel: {unique_code_sentinel}\n"));
    for line in 0..550usize {
        shared_code_block.push_str(&format!(
            "pub fn disagg_vector_kernel_{line:04}(acc: u64, x: u64) -> u64 {{ acc.wrapping_add(x ^ 0x{line:04x}) }}\n"
        ));
    }
    assert!(shared_code_block.len() >= 32 * 1024);

    let full_turn_a = format!(
        "Device A architecture review:\n```rust\n{shared_code_block}```\nPlease verify Range hydration."
    );
    let full_turn_b = format!(
        "Device A follow-up session reusing same 32 KiB module:\n```rust\n{shared_code_block}```\nAll set."
    );

    // Two distinct 512 KiB incompressible NativeMirrors -> both packed into ONE Mirror `.hpak` (~1 MiB)
    let mirror_a = deterministic_pseudo_random_bytes(512 * 1024, 0xAAAA_0001);
    let mirror_b = deterministic_pseudo_random_bytes(512 * 1024, 0xBBBB_0002);

    let out_a = ingest_exported_session(
        &IngestRequest {
            device_id: "dev-a-range".to_string(),
            harness: HarnessId::Antigravity,
            conversation_id: Some("conv-range-a".to_string()),
            title: "Range Hydration Target Session A".to_string(),
            project_identity_override: Some(project.clone()),
            created_at: "2026-12-04T03:00:00Z".to_string(),
            updated_at: "2026-12-04T03:01:00Z".to_string(),
            turns: vec![make_turn(
                0,
                TurnRole::Assistant,
                full_turn_a.clone(),
                "2026-12-04T03:00:30Z",
            )],
            artifacts: vec![IngestArtifact {
                relative_path: ".huma-native/antigravity/session_a.db".to_string(),
                artifact_kind: ArtifactKind::NativeMirror,
                bytes: mirror_a.clone(),
                mime_type: Some("application/x-sqlite3".to_string()),
            }],
            snapshot_kind: SnapshotKind::HeadLatest,
            ..Default::default()
        },
        &dev_a.db,
        &dev_a.cas,
        &dev_a.clock,
        &dlp,
        &policy,
    )
    .unwrap();

    let out_b = ingest_exported_session(
        &IngestRequest {
            device_id: "dev-a-range".to_string(),
            harness: HarnessId::Antigravity,
            conversation_id: Some("conv-range-b".to_string()),
            title: "Range Hydration Sibling Session B".to_string(),
            project_identity_override: Some(project.clone()),
            created_at: "2026-12-04T03:02:00Z".to_string(),
            updated_at: "2026-12-04T03:03:00Z".to_string(),
            turns: vec![make_turn(
                0,
                TurnRole::Assistant,
                full_turn_b.clone(),
                "2026-12-04T03:02:30Z",
            )],
            artifacts: vec![IngestArtifact {
                relative_path: ".huma-native/antigravity/session_b.db".to_string(),
                artifact_kind: ArtifactKind::NativeMirror,
                bytes: mirror_b.clone(),
                mime_type: Some("application/x-sqlite3".to_string()),
            }],
            snapshot_kind: SnapshotKind::HeadLatest,
            ..Default::default()
        },
        &dev_a.db,
        &dev_a.cas,
        &dev_a.clock,
        &dlp,
        &policy,
    )
    .unwrap();

    dev_a
        .engine
        .push_pending(
            &dev_a.db,
            &dev_a.cas,
            "origin",
            &PushOptions::new("dev-a-range"),
        )
        .await
        .unwrap();

    // Locate the single Mirror `.hpak` (~1 MiB) and single Text `.hpak` created on remote
    let mirror_pf_keys: Vec<String> = store
        .all_keys()
        .into_iter()
        .filter(|k| {
            layout::parse_packfile_key(k).is_some_and(|p| p.pack_class == PackClass::Mirror)
        })
        .collect();
    assert_eq!(mirror_pf_keys.len(), 1);
    let mirror_pf_key = mirror_pf_keys[0].clone();
    let full_mirror_pf_size = store.object_size(&mirror_pf_key).unwrap();
    assert!(full_mirror_pf_size > 1024 * 1024);

    // --- Device B pulls in OnDemand mode ---
    store.reset_metrics();
    let dev_b = DeviceNode::new("dev-b-range", store.clone(), VaultEncryptionConfig::Plaintext);
    let pull_rep = dev_b
        .engine
        .pull_and_apply(
            &dev_b.db,
            &dev_b.cas,
            &dev_b.clock,
            "origin",
            HydrationMode::OnDemand,
        )
        .await
        .unwrap();
    assert_eq!(pull_rep.turns_indexed, 2);

    // ZERO reads (neither full GET nor Range GET) on the Mirror `.hpak` during OnDemand pull!
    assert_eq!(
        store.full_get_count_for_key(&mirror_pf_key),
        0,
        "OnDemand pull MUST issue 0 full GETs on Mirror .hpak"
    );
    assert_eq!(
        store.range_get_count_for_key(&mirror_pf_key),
        0,
        "OnDemand pull MUST issue 0 Range GETs on Mirror .hpak"
    );

    // FTS5 search IMMEDIATELY finds text inside the 32 KiB disaggregated TurnBlob!
    let fts = dev_b
        .db
        .search_sessions_and_turns(unique_code_sentinel, 10)
        .unwrap();
    assert!(fts.used_fts5);
    assert_eq!(
        fts.turns.len(),
        2,
        "FTS5 must immediately index rehydrated 32 KiB TurnBlob across both sessions"
    );

    // Verify exact byte-for-byte Turn content rehydration (no <<HUMA_BLOB:...>> tokens remain!)
    let turns_a = dev_b.db.list_turns_for_session(out_a.session_id).unwrap();
    assert_eq!(turns_a.len(), 1);
    assert!(!turns_a[0].content.contains(TURN_BLOB_TOKEN_PREFIX));
    assert_eq!(turns_a[0].content, full_turn_a);

    let turns_b = dev_b.db.list_turns_for_session(out_b.session_id).unwrap();
    assert_eq!(turns_b[0].content, full_turn_b);

    // Verify Session A head is NOT hydrated yet, and its mirror chunk locations are persisted in SQLite!
    let head_a_before = dev_b
        .db
        .get_head(out_a.session_id, &out_a.head_id)
        .unwrap()
        .unwrap();
    assert!(head_a_before.has_native_mirror);
    assert!(!head_a_before.native_mirror_hydrated);

    let snap_a = dev_b
        .db
        .get_snapshot(head_a_before.head_snapshot_hash.as_ref().unwrap())
        .unwrap()
        .unwrap();
    let mirror_a_chunks = &snap_a.artifacts[0].chunk_hashes;
    assert!(
        mirror_a_chunks.len() >= 2,
        "512 KiB mirror should split into multiple FastCDC chunks"
    );

    let mut expected_range_bytes = 0u64;
    for ch in mirror_a_chunks {
        let rec = dev_b
            .db
            .get_remote_object("origin", "chunk", ch.as_str())
            .unwrap()
            .expect("Mirror chunk PackObjectLoc must be persisted in SQLite remote_objects");
        assert_eq!(rec.packfile_key.as_deref(), Some(mirror_pf_key.as_str()));
        assert_eq!(rec.pack_class, Some(PackClass::Mirror));
        expected_range_bytes += u64::from(rec.pack_length.unwrap());
    }

    // --- Device B lazily hydrates ONLY Session A via HTTP Range (`get_range`) ---
    store.reset_metrics();
    let hyd_rep = dev_b
        .engine
        .hydrate_head(
            &dev_b.db,
            &dev_b.cas,
            "origin",
            out_a.session_id,
            &out_a.head_id,
        )
        .await
        .unwrap();
    assert!(hyd_rep.native_mirror_hydrated);
    assert_eq!(hyd_rep.chunks_fetched, mirror_a_chunks.len());

    let range_metrics = store.metrics();
    assert_eq!(
        store.full_get_count_for_key(&mirror_pf_key),
        0,
        "hydrate_head MUST NOT full-GET Mirror .hpak"
    );
    assert_eq!(
        range_metrics.range_get_calls,
        mirror_a_chunks.len() as u64,
        "each missing Mirror chunk must be fetched with exact get_range"
    );
    assert_eq!(
        range_metrics.range_bytes_read, expected_range_bytes,
        "InMemoryObjectStore must read exact chunk range bytes"
    );
    assert!(
        range_metrics.range_bytes_read < full_mirror_pf_size,
        "Range hydration of Session A ({} B) MUST read strictly less than full Mirror .hpak ({} B)",
        range_metrics.range_bytes_read,
        full_mirror_pf_size
    );

    // Verify exact 512 KiB mirror restored byte-for-byte!
    let restored_a =
        hydrate_head_snapshot(&dev_b.db, &dev_b.cas, out_a.session_id, &out_a.head_id).unwrap();
    assert_eq!(restored_a.artifacts[0].bytes, mirror_a);

    // Session B remains unhydrated (its chunks were never fetched!)
    let head_b_after = dev_b
        .db
        .get_head(out_b.session_id, &out_b.head_id)
        .unwrap()
        .unwrap();
    assert!(!head_b_after.native_mirror_hydrated);
}

// ---------------------------------------------------------------------------
// Test 3: Backward Compatibility with Legacy `v2.0.x` Loose Objects
// ---------------------------------------------------------------------------

#[tokio::test]
async fn backward_compat_mixes_legacy_loose_v20_and_plan_c_packfiles_seamlessly() {
    let store = Arc::new(InMemoryObjectStore::new());
    let dlp = DefaultDlpScanner::new();
    let policy = DlpPolicy::default();
    let project = make_project("git-2000000000000003", "plan-c-backward-compat");

    let dev_a = DeviceNode::new("dev-a-compat", store.clone(), VaultEncryptionConfig::Plaintext);

    let mirror_legacy = deterministic_pseudo_random_bytes(180 * 1024, 0x1111_2222);
    let mirror_packfile = deterministic_pseudo_random_bytes(180 * 1024, 0x3333_4444);

    // Session 1 pushed with `use_packfiles: false` (legacy `v2/objects/...`)
    let out_legacy = ingest_exported_session(
        &IngestRequest {
            device_id: "dev-a-compat".to_string(),
            harness: HarnessId::Codex,
            conversation_id: Some("conv-legacy-v20".to_string()),
            title: "Legacy v2.0 Loose Session".to_string(),
            project_identity_override: Some(project.clone()),
            created_at: "2026-12-04T04:00:00Z".to_string(),
            updated_at: "2026-12-04T04:00:10Z".to_string(),
            turns: vec![make_turn(
                0,
                TurnRole::User,
                "LegacyLooseSentinelV20_Alpha",
                "2026-12-04T04:00:05Z",
            )],
            artifacts: vec![IngestArtifact {
                relative_path: "legacy.bin".to_string(),
                artifact_kind: ArtifactKind::NativeMirror,
                bytes: mirror_legacy.clone(),
                mime_type: Some("application/octet-stream".to_string()),
            }],
            snapshot_kind: SnapshotKind::HeadLatest,
            ..Default::default()
        },
        &dev_a.db,
        &dev_a.cas,
        &dev_a.clock,
        &dlp,
        &policy,
    )
    .unwrap();

    dev_a
        .engine
        .push_pending(
            &dev_a.db,
            &dev_a.cas,
            "origin",
            &PushOptions::new("dev-a-compat").with_use_packfiles(false),
        )
        .await
        .unwrap();

    assert!(store
        .all_keys()
        .iter()
        .any(|k| k.starts_with(layout::PACKS_PREFIX)));
    assert!(store
        .all_keys()
        .iter()
        .any(|k| k.starts_with(layout::CHUNKS_PREFIX)));

    // Session 2 pushed with `use_packfiles: true` (`v2/packfiles/...`)
    let out_pack = ingest_exported_session(
        &IngestRequest {
            device_id: "dev-a-compat".to_string(),
            harness: HarnessId::ClaudeCode,
            conversation_id: Some("conv-plan-c-v21".to_string()),
            title: "Plan C Packfile Session".to_string(),
            project_identity_override: Some(project.clone()),
            created_at: "2026-12-04T04:05:00Z".to_string(),
            updated_at: "2026-12-04T04:05:10Z".to_string(),
            turns: vec![make_turn(
                0,
                TurnRole::Assistant,
                "PlanCPackfileSentinelV21_Beta",
                "2026-12-04T04:05:05Z",
            )],
            artifacts: vec![IngestArtifact {
                relative_path: "packfile.bin".to_string(),
                artifact_kind: ArtifactKind::NativeMirror,
                bytes: mirror_packfile.clone(),
                mime_type: Some("application/octet-stream".to_string()),
            }],
            snapshot_kind: SnapshotKind::HeadLatest,
            ..Default::default()
        },
        &dev_a.db,
        &dev_a.cas,
        &dev_a.clock,
        &dlp,
        &policy,
    )
    .unwrap();

    dev_a
        .engine
        .push_pending(
            &dev_a.db,
            &dev_a.cas,
            "origin",
            &PushOptions::new("dev-a-compat").with_use_packfiles(true),
        )
        .await
        .unwrap();

    assert!(store
        .all_keys()
        .iter()
        .any(|k| k.starts_with(layout::PACKFILES_PREFIX)));

    // Device B pulls in OnDemand mode, searches BOTH via FTS5, and hydrates BOTH seamlessly!
    let dev_b = DeviceNode::new("dev-b-compat", store.clone(), VaultEncryptionConfig::Plaintext);
    dev_b
        .engine
        .pull_and_apply(
            &dev_b.db,
            &dev_b.cas,
            &dev_b.clock,
            "origin",
            HydrationMode::OnDemand,
        )
        .await
        .unwrap();

    assert_eq!(dev_b.db.count_sessions(None).unwrap(), 2);
    assert_eq!(
        dev_b
            .db
            .search_sessions_and_turns("LegacyLooseSentinelV20_Alpha", 10)
            .unwrap()
            .turns
            .len(),
        1
    );
    assert_eq!(
        dev_b
            .db
            .search_sessions_and_turns("PlanCPackfileSentinelV21_Beta", 10)
            .unwrap()
            .turns
            .len(),
        1
    );

    // Hydrate legacy session (falls back cleanly to `v2/objects/chunks/...`)
    dev_b
        .engine
        .hydrate_head(
            &dev_b.db,
            &dev_b.cas,
            "origin",
            out_legacy.session_id,
            &out_legacy.head_id,
        )
        .await
        .unwrap();
    let restored_legacy = hydrate_head_snapshot(
        &dev_b.db,
        &dev_b.cas,
        out_legacy.session_id,
        &out_legacy.head_id,
    )
    .unwrap();
    assert_eq!(restored_legacy.artifacts[0].bytes, mirror_legacy);

    // Hydrate Plan C packfile session (uses `get_range` on `v2/packfiles/.../mirror-*.hpak`)
    store.reset_metrics();
    dev_b
        .engine
        .hydrate_head(
            &dev_b.db,
            &dev_b.cas,
            "origin",
            out_pack.session_id,
            &out_pack.head_id,
        )
        .await
        .unwrap();
    assert!(store.metrics().range_get_calls >= 1);
    let restored_pack = hydrate_head_snapshot(
        &dev_b.db,
        &dev_b.cas,
        out_pack.session_id,
        &out_pack.head_id,
    )
    .unwrap();
    assert_eq!(restored_pack.artifacts[0].bytes, mirror_packfile);
}

// ---------------------------------------------------------------------------
// Test 4: LSM L0 -> L1 Compact + 7-Day Grace-Period Packfile GC + Quota Stats
// ---------------------------------------------------------------------------

#[tokio::test]
async fn lsm_l0_to_l1_compact_seven_day_packfile_gc_and_quota_accounting() {
    let store = Arc::new(InMemoryObjectStore::new());
    let dlp = DefaultDlpScanner::new();
    let policy = DlpPolicy::default();
    let project = make_project("git-2000000000000004", "plan-c-lsm-compact-gc");

    let dev_a = DeviceNode::new("dev-a-lsm", store.clone(), VaultEncryptionConfig::Plaintext);
    let push_opts = PushOptions::new("dev-a-lsm");

    // Perform 4 separate small pushes -> creates 4 distinct small L0 Text `.hpak` files!
    let mut sessions = Vec::new();
    for i in 0..4usize {
        let big_code: String = (0..100)
            .map(|l| format!("fn lsm_l0_round_{i}_line_{l:03}() -> usize {{ {i} * 1000 + {l} }}\n"))
            .collect();
        let req = IngestRequest {
            device_id: "dev-a-lsm".to_string(),
            harness: HarnessId::ClaudeCode,
            conversation_id: Some(format!("conv-lsm-{i}")),
            title: format!("LSM Round {i}"),
            project_identity_override: Some(project.clone()),
            created_at: format!("2026-12-01T1{i}:00:00Z"),
            updated_at: format!("2026-12-01T1{i}:01:00Z"),
            turns: vec![make_turn(
                0,
                TurnRole::Assistant,
                format!("L0 Push #{i}:\n```rust\n{big_code}```\nLSM_SENTINEL_ROUND_{i}"),
                &format!("2026-12-01T1{i}:00:30Z"),
            )],
            snapshot_kind: SnapshotKind::HeadLatest,
            ..Default::default()
        };
        let out =
            ingest_exported_session(&req, &dev_a.db, &dev_a.cas, &dev_a.clock, &dlp, &policy)
                .unwrap();
        sessions.push(out);
        dev_a
            .engine
            .push_pending(&dev_a.db, &dev_a.cas, "origin", &push_opts)
            .await
            .unwrap();
    }

    let l0_packfiles: Vec<String> = store
        .all_keys()
        .into_iter()
        .filter(|k| {
            layout::parse_packfile_key(k)
                .is_some_and(|p| p.pack_class == PackClass::Text && !p.is_l1)
        })
        .collect();
    assert_eq!(
        l0_packfiles.len(),
        4,
        "4 separate small pushes must produce 4 small L0 Text .hpak files"
    );

    // Verify quota breakdown counts all 4 L0 packfiles in `packfile_count` & `packfiles_bytes`
    let pre_objects = store.list_prefix("v2/").await.unwrap();
    let pre_quota = build_quota_report(&pre_objects, &RemoteQuotaPolicy::r2_free(), None);
    assert_eq!(pre_quota.packfile_count, 4);
    assert!(pre_quota.packfiles_bytes > 0);
    assert!(pre_quota.total_used_bytes >= pre_quota.packfiles_bytes);

    let catalog = dev_a.engine.catalog();

    // 1. Dry-run Compact: 100% read-only (0 writes), reports consolidating 4 L0 -> 1 L1!
    let puts_before_dry = store.metrics().puts;
    let dry_rep = catalog
        .compact_explicit(CompactOptions {
            dry_run: true,
            zstd_level: 9,
            min_wal_segments: 1,
        })
        .await
        .unwrap();
    assert!(dry_rep.dry_run);
    assert_eq!(dry_rep.wal_segments_compacted, 4);
    assert_eq!(dry_rep.packfiles_compacted, 4);
    assert_eq!(dry_rep.l1_packfiles_created, 1);
    assert_eq!(
        store.metrics().puts,
        puts_before_dry,
        "compact dry_run MUST perform zero writes"
    );

    // 2. Live Compact: writes 1 consolidated L1 Text `.hpak` + 1 `.hepoch` (0 deletes!)
    let live_rep = catalog
        .compact_explicit(CompactOptions {
            dry_run: false,
            zstd_level: 9,
            min_wal_segments: 1,
        })
        .await
        .unwrap();
    assert!(!live_rep.dry_run);
    assert_eq!(live_rep.wal_segments_compacted, 4);
    assert_eq!(live_rep.packfiles_compacted, 4);
    assert_eq!(live_rep.l1_packfiles_created, 1);
    assert_eq!(store.metrics().deletes, 0);

    let l1_packfiles: Vec<String> = store
        .all_keys()
        .into_iter()
        .filter(|k| {
            layout::parse_packfile_key(k).is_some_and(|p| p.pack_class == PackClass::Text && p.is_l1)
        })
        .collect();
    assert_eq!(
        l1_packfiles.len(),
        1,
        "LSM compaction must create 1 consolidated L1 Text .hpak"
    );
    let l1_key = l1_packfiles[0].clone();

    // 3. Backdate the 4 old L0 packfiles + 4 old WALs + L1 packfile to 10 days ago:
    //    GC MUST delete the 4 superseded L0 `.hpak`s + 4 superseded WALs, while NEVER deleting
    //    the live L1 `.hpak`!
    let ten_days_ago = (Utc::now() - ChronoDuration::days(10)).to_rfc3339();
    for k in &l0_packfiles {
        assert!(store.set_last_modified(k, ten_days_ago.clone()));
    }
    for wal_key in store.all_keys().into_iter().filter(|k| k.ends_with(".hwal")) {
        assert!(store.set_last_modified(&wal_key, ten_days_ago.clone()));
    }
    // Backdate L1 too to prove live L1 packfile is NEVER deleted regardless of age!
    assert!(store.set_last_modified(&l1_key, ten_days_ago));

    // Also verify GC dry_run reports exact 4 packfiles to delete with 0 actual deletes
    let gc_dry = catalog
        .gc_explicit(GcOptions {
            dry_run: true,
            grace_period_days: 7,
            prune_old_wals: true,
            prune_orphan_chunks: true,
        })
        .await
        .unwrap();
    assert_eq!(gc_dry.packfiles_deleted, 4);
    assert_eq!(gc_dry.wals_deleted, 4);
    assert_eq!(store.metrics().deletes, 0);

    // Run live GC
    let gc_live = catalog
        .gc_explicit(GcOptions {
            dry_run: false,
            grace_period_days: 7,
            prune_old_wals: true,
            prune_orphan_chunks: true,
        })
        .await
        .unwrap();
    assert_eq!(gc_live.packfiles_deleted, 4);
    assert_eq!(gc_live.wals_deleted, 4);
    assert_eq!(gc_live.bytes_reclaimed, gc_dry.bytes_reclaimed);

    for old_l0 in &l0_packfiles {
        assert!(
            !store.exists(old_l0).await.unwrap(),
            "old L0 packfile '{old_l0}' must be deleted after 7-day grace GC"
        );
    }
    assert!(
        store.exists(&l1_key).await.unwrap(),
        "live L1 packfile '{l1_key}' MUST be preserved by GC"
    );

    // Post-GC quota breakdown reflects ONLY the 1 surviving L1 packfile!
    let post_objects = store.list_prefix("v2/").await.unwrap();
    let post_breakdown = summarize_remote_storage(&post_objects);
    assert_eq!(post_breakdown.packfile_count, 1);
    assert_eq!(
        post_breakdown.packfiles_bytes,
        store.object_size(&l1_key).unwrap()
    );

    // 4. Fresh Device C pulls cleanly from ONLY the Epoch + 1 L1 Text `.hpak`!
    store.reset_metrics();
    let dev_c = DeviceNode::new("dev-c-lsm", store.clone(), VaultEncryptionConfig::Plaintext);
    let pull_c = dev_c
        .engine
        .pull_and_apply(
            &dev_c.db,
            &dev_c.cas,
            &dev_c.clock,
            "origin",
            HydrationMode::OnDemand,
        )
        .await
        .unwrap();
    assert_eq!(dev_c.db.count_sessions(None).unwrap(), 4);
    assert_eq!(pull_c.turns_indexed, 4);
    assert_eq!(
        store.full_get_count_for_key(&l1_key),
        1,
        "fresh Device C must download the consolidated L1 packfile ONCE"
    );

    for i in 0..4usize {
        let needle = format!("LSM_SENTINEL_ROUND_{i}");
        let hits = dev_c.db.search_sessions_and_turns(&needle, 10).unwrap();
        assert_eq!(hits.turns.len(), 1, "missing turn for {needle}");
        let code_needle = format!("lsm_l0_round_{i}_line_050");
        let code_hits = dev_c
            .db
            .search_sessions_and_turns(&code_needle, 10)
            .unwrap();
        assert_eq!(
            code_hits.turns.len(),
            1,
            "missing rehydrated TurnBlob code for {code_needle}"
        );
    }
}

// ---------------------------------------------------------------------------
// Test 5: True Byte-Range `ObjectStore::get_range` Across All 6 Backends
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct MockReq {
    method: String,
    path: String,
    headers: HashMap<String, String>,
}

#[derive(Debug, Clone)]
struct MockResp {
    status: u16,
    reason: &'static str,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

type HandlerFn =
    Arc<dyn Fn(MockReq) -> Pin<Box<dyn Future<Output = MockResp> + Send>> + Send + Sync>;

async fn spawn_range_mock_server(handler: HandlerFn) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://127.0.0.1:{}", addr.port());

    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let h = handler.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let header_end = loop {
                    let n = match stream.read(&mut tmp).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => n,
                    };
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break pos + 4;
                    }
                };
                let head_str = String::from_utf8_lossy(&buf[..header_end]);
                let mut lines = head_str.lines();
                let first = lines.next().unwrap_or("");
                let mut parts = first.split_whitespace();
                let method = parts.next().unwrap_or("GET").to_string();
                let path = parts.next().unwrap_or("/").to_string();
                let mut headers = HashMap::new();
                for line in lines {
                    if let Some((k, v)) = line.split_once(':') {
                        headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
                    }
                }
                let resp = h(MockReq {
                    method,
                    path,
                    headers,
                })
                .await;
                let mut raw = format!(
                    "HTTP/1.1 {} {}\r\nContent-Length: {}\r\nConnection: close\r\n",
                    resp.status,
                    resp.reason,
                    resp.body.len()
                );
                for (k, v) in resp.headers {
                    raw.push_str(&format!("{k}: {v}\r\n"));
                }
                raw.push_str("\r\n");
                let _ = stream.write_all(raw.as_bytes()).await;
                let _ = stream.write_all(&resp.body).await;
                let _ = stream.shutdown().await;
            });
        }
    });

    (base_url, handle)
}

fn parse_bytes_range(header: &str) -> Option<(usize, usize)> {
    let rest = header.trim().strip_prefix("bytes=")?;
    let (s, e) = rest.split_once('-')?;
    Some((s.parse().ok()?, e.parse().ok()?))
}

#[tokio::test]
async fn get_range_works_across_memory_local_s3_webdav_gdrive_and_rclone() {
    let payload: Vec<u8> = (0..4096u32).map(|i| ((i * 31 + 7) % 251) as u8).collect();
    let expected_mid = payload[1000..1512].to_vec();
    let expected_tail = payload[4000..4096].to_vec();

    // 1. InMemoryObjectStore
    let mem = InMemoryObjectStore::new();
    mem.put("v2/packfiles/test/blob.hpak", payload.clone(), PutOptions::default())
        .await
        .unwrap();
    mem.reset_metrics();
    assert_eq!(
        mem.get_range("v2/packfiles/test/blob.hpak", 1000, 512)
            .await
            .unwrap(),
        Some(expected_mid.clone())
    );
    assert_eq!(
        mem.get_range("v2/packfiles/test/missing.hpak", 0, 10)
            .await
            .unwrap(),
        None
    );
    let m = mem.metrics();
    assert_eq!(m.gets, 0);
    assert_eq!(m.range_get_calls, 2);
    assert_eq!(m.range_bytes_read, 512);

    // 2. LocalObjectStore (`tokio::fs::File` seek + take)
    let local_dir = tempfile::tempdir().unwrap();
    let local = LocalObjectStore::new(local_dir.path());
    local
        .put("v2/packfiles/test/blob.hpak", payload.clone(), PutOptions::default())
        .await
        .unwrap();
    assert_eq!(
        local
            .get_range("v2/packfiles/test/blob.hpak", 1000, 512)
            .await
            .unwrap(),
        Some(expected_mid.clone())
    );
    assert_eq!(
        local
            .get_range("v2/packfiles/test/blob.hpak", 4000, 200)
            .await
            .unwrap(),
        Some(expected_tail.clone())
    );
    assert_eq!(
        local
            .get_range("v2/packfiles/test/blob.hpak", 100, 0)
            .await
            .unwrap(),
        Some(Vec::new())
    );
    assert_eq!(
        local
            .get_range("v2/packfiles/test/missing.hpak", 0, 64)
            .await
            .unwrap(),
        None
    );

    // 3. S3ObjectStore (signed Range header -> 206 Partial Content, 200 OK fallback, 404 -> None)
    let s3_payload = payload.clone();
    let s3_ranges_seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let s3_ranges_clone = s3_ranges_seen.clone();
    let s3_calls = Arc::new(AtomicUsize::new(0));
    let s3_calls_clone = s3_calls.clone();
    let (s3_url, s3_handle) = spawn_range_mock_server(Arc::new(move |req| {
        let data = s3_payload.clone();
        let ranges = s3_ranges_clone.clone();
        let calls = s3_calls_clone.clone();
        Box::pin(async move {
            if req.path.contains("missing") {
                return MockResp {
                    status: 404,
                    reason: "Not Found",
                    headers: vec![],
                    body: vec![],
                };
            }
            let auth = req.headers.get("authorization").cloned().unwrap_or_default();
            assert!(
                auth.contains("SignedHeaders=") && auth.contains("range"),
                "S3 SigV4 MUST sign the Range header, got: {auth}"
            );
            let range_hdr = req.headers.get("range").cloned().unwrap_or_default();
            ranges.lock().unwrap().push(range_hdr.clone());
            let call_num = calls.fetch_add(1, Ordering::SeqCst);
            if call_num == 0 {
                // 206 Partial Content
                let (s, e) = parse_bytes_range(&range_hdr).unwrap();
                MockResp {
                    status: 206,
                    reason: "Partial Content",
                    headers: vec![(
                        "Content-Range".to_string(),
                        format!("bytes {s}-{e}/{}", data.len()),
                    )],
                    body: data[s..=e].to_vec(),
                }
            } else {
                // 200 OK (simulate proxy ignoring Range -> client must slice cleanly!)
                MockResp {
                    status: 200,
                    reason: "OK",
                    headers: vec![],
                    body: data,
                }
            }
        })
    }))
    .await;

    let mut s3_cfg = S3Config::new(
        RemoteKind::S3,
        "test-bucket",
        "us-east-1",
        "AKIA_TEST",
        "SECRET_TEST",
    );
    s3_cfg.endpoint = Some(s3_url);
    s3_cfg.path_style = true;
    let s3 = S3ObjectStore::new(s3_cfg).unwrap();
    assert_eq!(
        s3.get_range("v2/packfiles/test/blob.hpak", 1000, 512)
            .await
            .unwrap(),
        Some(expected_mid.clone())
    );
    assert_eq!(
        s3.get_range("v2/packfiles/test/blob.hpak", 4000, 96)
            .await
            .unwrap(),
        Some(expected_tail.clone())
    );
    assert_eq!(
        s3.get_range("v2/packfiles/test/missing.hpak", 0, 16)
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        *s3_ranges_seen.lock().unwrap(),
        vec!["bytes=1000-1511", "bytes=4000-4095"]
    );
    s3_handle.abort();

    // 4. WebdavObjectStore (206 Partial Content, 200 OK fallback, 404 -> None)
    let dav_payload = payload.clone();
    let dav_calls = Arc::new(AtomicUsize::new(0));
    let dav_calls_clone = dav_calls.clone();
    let (dav_url, dav_handle) = spawn_range_mock_server(Arc::new(move |req| {
        let data = dav_payload.clone();
        let calls = dav_calls_clone.clone();
        Box::pin(async move {
            if req.path.contains("missing") {
                return MockResp {
                    status: 404,
                    reason: "Not Found",
                    headers: vec![],
                    body: vec![],
                };
            }
            let range_hdr = req.headers.get("range").cloned().unwrap_or_default();
            let (s, e) = parse_bytes_range(&range_hdr).unwrap();
            if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                MockResp {
                    status: 206,
                    reason: "Partial Content",
                    headers: vec![],
                    body: data[s..=e].to_vec(),
                }
            } else {
                MockResp {
                    status: 200,
                    reason: "OK",
                    headers: vec![],
                    body: data,
                }
            }
        })
    }))
    .await;

    let dav = WebdavObjectStore::new(WebdavConfig::new(format!("{dav_url}/dav"))).unwrap();
    assert_eq!(
        dav.get_range("v2/packfiles/test/blob.hpak", 1000, 512)
            .await
            .unwrap(),
        Some(expected_mid.clone())
    );
    assert_eq!(
        dav.get_range("v2/packfiles/test/blob.hpak", 4000, 96)
            .await
            .unwrap(),
        Some(expected_tail.clone())
    );
    assert_eq!(
        dav.get_range("v2/packfiles/test/missing.hpak", 0, 16)
            .await
            .unwrap(),
        None
    );
    dav_handle.abort();

    // 5. GoogleDriveObjectStore (alt=media Range GET -> 206, 200 fallback, 404 -> None)
    let gd_payload = payload.clone();
    let gd_media_calls = Arc::new(AtomicUsize::new(0));
    let gd_media_calls_clone = gd_media_calls.clone();
    let (gd_url, gd_handle) = spawn_range_mock_server(Arc::new(move |req| {
        let data = gd_payload.clone();
        let calls = gd_media_calls_clone.clone();
        Box::pin(async move {
            if req.method == "GET" && req.path.starts_with("/drive/v3/files?") {
                if req.path.contains("missing.hpak") {
                    return MockResp {
                        status: 200,
                        reason: "OK",
                        headers: vec![("Content-Type".into(), "application/json".into())],
                        body: br#"{"files":[]}"#.to_vec(),
                    };
                }
                if req.path.contains("blob.hpak") {
                    return MockResp {
                        status: 200,
                        reason: "OK",
                        headers: vec![("Content-Type".into(), "application/json".into())],
                        body: br#"{"files":[{"id":"file-blob-1","name":"blob.hpak","size":"4096"}]}"#
                            .to_vec(),
                    };
                }
                return MockResp {
                    status: 200,
                    reason: "OK",
                    headers: vec![("Content-Type".into(), "application/json".into())],
                    body: br#"{"files":[{"id":"folder-1","name":"dir","mimeType":"application/vnd.google-apps.folder"}]}"#.to_vec(),
                };
            }
            if req.path == "/drive/v3/files/file-blob-1?alt=media" {
                let range_hdr = req.headers.get("range").cloned().unwrap_or_default();
                let (s, e) = parse_bytes_range(&range_hdr).unwrap();
                if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    return MockResp {
                        status: 206,
                        reason: "Partial Content",
                        headers: vec![],
                        body: data[s..=e].to_vec(),
                    };
                }
                return MockResp {
                    status: 200,
                    reason: "OK",
                    headers: vec![],
                    body: data,
                };
            }
            MockResp {
                status: 404,
                reason: "Not Found",
                headers: vec![],
                body: vec![],
            }
        })
    }))
    .await;

    let gd = GoogleDriveObjectStore::new(GoogleDriveConfig {
        space: GdriveSpace::Drive,
        folder_path: String::new(),
        access_token: Some("test-access-token".to_string()),
        api_base_url: format!("{gd_url}/drive/v3"),
        upload_base_url: format!("{gd_url}/upload/drive/v3"),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(
        gd.get_range("v2/packfiles/blob.hpak", 1000, 512)
            .await
            .unwrap(),
        Some(expected_mid.clone())
    );
    assert_eq!(
        gd.get_range("v2/packfiles/blob.hpak", 4000, 96)
            .await
            .unwrap(),
        Some(expected_tail.clone())
    );
    assert_eq!(
        gd.get_range("v2/packfiles/missing.hpak", 0, 16)
            .await
            .unwrap(),
        None
    );
    gd_handle.abort();

    // 6. RcloneObjectStore (`cat --offset <n> --count <len>` + graceful full-cat fallback)
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let rdir = tempfile::tempdir().unwrap();
        let data_file = rdir.path().join("blob.hpak");
        std::fs::write(&data_file, &payload).unwrap();
        let argv_log = rdir.path().join("argv.log");

        // Native `--offset` + `--count` fake rclone
        let fake_rclone = rdir.path().join("fake-rclone-range");
        let script = format!(
            r#"#!/bin/sh
set -eu
printf '%s\n' "$*" >> '{}'
if [ "$1" = "cat" ]; then
  offset=0
  count=-1
  shift
  while [ "$#" -gt 0 ]; do
    case "$1" in
      --offset) offset="$2"; shift 2 ;;
      --count) count="$2"; shift 2 ;;
      --log-level) shift 2 ;;
      --) shift; break ;;
      *) shift ;;
    esac
  done
  target="$1"
  case "$target" in
    *missing*) echo "object not found" >&2; exit 3 ;;
  esac
  if [ "$count" -ge 0 ]; then
    dd if='{}' bs=1 skip="$offset" count="$count" 2>/dev/null
  else
    cat '{}'
  fi
  exit 0
fi
exit 1
"#,
            argv_log.display(),
            data_file.display(),
            data_file.display()
        );
        std::fs::write(&fake_rclone, script).unwrap();
        let mut perms = std::fs::metadata(&fake_rclone).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fake_rclone, perms).unwrap();

        let rclone = RcloneObjectStore::new(RcloneConfig {
            remote_name: "huma-gdrive".to_string(),
            remote_path: "vault".to_string(),
            rclone_bin: Some(fake_rclone.to_string_lossy().into_owned()),
        })
        .unwrap();

        assert_eq!(
            rclone
                .get_range("v2/packfiles/test/blob.hpak", 1000, 512)
                .await
                .unwrap(),
            Some(expected_mid.clone())
        );
        assert_eq!(
            rclone
                .get_range("v2/packfiles/test/missing.hpak", 0, 16)
                .await
                .unwrap(),
            None
        );

        let logged = std::fs::read_to_string(&argv_log).unwrap();
        let first_line = logged.lines().next().unwrap();
        assert_eq!(
            first_line,
            "cat --offset 1000 --count 512 --log-level ERROR -- huma-gdrive:vault/v2/packfiles/test/blob.hpak"
        );

        // Fallback fake rclone rejecting `--offset` -> transparently falls back to full `cat` + slice!
        let fake_fallback = rdir.path().join("fake-rclone-fallback");
        let fb_script = format!(
            r#"#!/bin/sh
set -eu
for arg in "$@"; do
  if [ "$arg" = "--offset" ]; then
    echo "Error: unknown flag: --offset" >&2
    exit 1
  fi
done
cat '{}'
"#,
            data_file.display()
        );
        std::fs::write(&fake_fallback, fb_script).unwrap();
        let mut fb_perms = std::fs::metadata(&fake_fallback).unwrap().permissions();
        fb_perms.set_mode(0o755);
        std::fs::set_permissions(&fake_fallback, fb_perms).unwrap();

        let rclone_fb = RcloneObjectStore::new(RcloneConfig {
            remote_name: "huma-gdrive".to_string(),
            remote_path: "vault".to_string(),
            rclone_bin: Some(fake_fallback.to_string_lossy().into_owned()),
        })
        .unwrap();
        assert_eq!(
            rclone_fb
                .get_range("v2/packfiles/test/blob.hpak", 1000, 512)
                .await
                .unwrap(),
            Some(expected_mid)
        );
    }
}
