//! Phase 2 Mode A Acceptance Tests:
//! 1. 10-node high-frequency concurrent push stress test (0 locks, 0 conflicts, 0 retries, 0 loss)
//! 2. 20 MiB `.db` × 20 incremental appends FastCDC cloud wire traffic test (< 30% wire bytes, 0 exists())
//! 3. Lazy (`OnDemand`) vs `Eager` hydration + immediate FTS5 search + byte-for-byte restore
//! 4. `HUMAENC2` encrypted vault + wrong-key rejection + plaintext-leak prevention
//! 5. Explicit Compact (dry-run & live) + brand-new PC 3 bootstrap + 7-day grace-period GC

use chrono::{Duration as ChronoDuration, Utc};
use huma_core::cas::LocalCasStore;
use huma_core::crypto::envelope::has_humaenc2_magic;
use huma_core::crypto::providers::{Argon2Config, PassphraseKeyProvider};
use huma_core::db::{SessionListFilter, V2Database};
use huma_core::dlp::DefaultDlpScanner;
use huma_core::error::CoreError;
use huma_core::fingerprint::ProjectIdentity;
use huma_core::hash::hash_chunk;
use huma_core::hlc::HlcClock;
use huma_core::ids::{HarnessId, ProjectId};
use huma_core::ingest::{
    hydrate_head_snapshot, ingest_exported_session, IngestArtifact, IngestRequest, IngestTurn,
};
use huma_core::model::{
    ArtifactKind, EncTier, KeyScope, ProjectKind, SnapshotKind, TurnRole, TurnStatus, TurnType,
};
use huma_core::traits::{DlpPolicy, KeyProvider};
use huma_storage::mode_a::layout;
use huma_storage::{
    CompactOptions, GcOptions, HydrationMode, InMemoryObjectStore, ModeACatalog, ModeASyncEngine,
    ObjectStore, PushOptions, PutOptions, StorageError, SyncCatalog, VaultEncryptionConfig,
};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;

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

fn make_project_identity(id: &str, name: &str) -> ProjectIdentity {
    ProjectIdentity {
        project_id: ProjectId::new(id).unwrap(),
        name: name.to_string(),
        kind: ProjectKind::Git,
        root_path: None,
        git_root_commit: Some("1111111111111111111111111111111111111111".to_string()),
        git_remote_url: Some(format!("github.com/huma-test/{name}")),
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

struct TestNode {
    device_id: String,
    _tmp: TempDir,
    db: V2Database,
    cas: LocalCasStore,
    clock: HlcClock,
    engine: ModeASyncEngine,
}

impl TestNode {
    fn new(device_id: &str, store: Arc<dyn ObjectStore>, enc: VaultEncryptionConfig) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let db = V2Database::open(tmp.path().join("index.db")).unwrap();
        let cas = LocalCasStore::open(tmp.path()).unwrap();
        let clock = HlcClock::for_device(device_id);
        let catalog = Arc::new(ModeACatalog::with_encryption(store, enc));
        let engine = ModeASyncEngine::new(catalog);
        Self {
            device_id: device_id.to_string(),
            _tmp: tmp,
            db,
            cas,
            clock,
            engine,
        }
    }
}

// ---------------------------------------------------------------------------
// 1. 10-Node High-Frequency Concurrent Push Stress Test
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ten_node_high_frequency_concurrent_push_stress_test() {
    let store = Arc::new(InMemoryObjectStore::new().with_latency(Duration::from_millis(1)));
    let dlp = Arc::new(DefaultDlpScanner::new());
    let policy = DlpPolicy::default();
    let project = make_project_identity("git-a1b2c3d4e5f60708", "huma-stress-repo");

    const NUM_NODES: usize = 10;
    const ROUNDS: usize = 4;

    // Spawn 10 independent concurrent writers pushing simultaneously across multiple rounds
    let mut handles = Vec::with_capacity(NUM_NODES);
    for idx in 0..NUM_NODES {
        let store_clone: Arc<dyn ObjectStore> = store.clone();
        let dlp_clone = dlp.clone();
        let policy_clone = policy.clone();
        let project_clone = project.clone();

        handles.push(tokio::spawn(async move {
            let device_id = format!("node-{:02}", idx + 1);
            let node = TestNode::new(&device_id, store_clone, VaultEncryptionConfig::Plaintext);
            let push_opts = PushOptions::new(&device_id);

            let mut accumulated_turns = Vec::new();
            let mut total_pushed_events = 0usize;

            for round in 0..ROUNDS {
                let step_u = (round * 2) as u64;
                let step_a = (round * 2 + 1) as u64;
                let ts_u = format!("2026-12-03T10:{:02}:{:02}Z", idx, round * 2);
                let ts_a = format!("2026-12-03T10:{:02}:{:02}Z", idx, round * 2 + 1);
                accumulated_turns.push(make_turn(
                    step_u,
                    TurnRole::User,
                    format!("Request from {device_id} round {round}: optimize pipeline"),
                    &ts_u,
                ));
                accumulated_turns.push(make_turn(
                    step_a,
                    TurnRole::Assistant,
                    format!("Completed work on {device_id} round {round} with zero locks"),
                    &ts_a,
                ));

                // 1) Node-unique session
                let req = IngestRequest {
                    device_id: device_id.clone(),
                    harness: if idx % 2 == 0 {
                        HarnessId::Antigravity
                    } else {
                        HarnessId::ClaudeCode
                    },
                    conversation_id: Some(format!("conv-{device_id}")),
                    title: format!("Stress Task {device_id}"),
                    project_identity_override: Some(project_clone.clone()),
                    created_at: format!("2026-12-03T10:{:02}:00Z", idx),
                    updated_at: ts_a.clone(),
                    turns: accumulated_turns.clone(),
                    tags: vec![format!("node-{}", idx + 1), "stress".to_string()],
                    artifacts: vec![IngestArtifact {
                        relative_path: format!("notes-{round}.md"),
                        artifact_kind: ArtifactKind::User,
                        bytes: format!("Artifact payload {device_id} r{round}").into_bytes(),
                        mime_type: Some("text/markdown".to_string()),
                    }],
                    snapshot_kind: SnapshotKind::HeadLatest,
                    ..Default::default()
                };

                ingest_exported_session(
                    &req,
                    &node.db,
                    &node.cas,
                    &node.clock,
                    dlp_clone.as_ref(),
                    &policy_clone,
                )
                .unwrap();

                let push_rep = node
                    .engine
                    .push_pending(&node.db, &node.cas, "origin", &push_opts)
                    .await
                    .unwrap();
                assert!(push_rep.events_pushed >= 1);
                total_pushed_events += push_rep.events_pushed;
            }

            (node, total_pushed_events)
        }));
    }

    let mut nodes = Vec::with_capacity(NUM_NODES);
    let mut total_events_pushed = 0usize;
    for h in handles {
        let (node, cnt) = h.await.unwrap();
        nodes.push(node);
        total_events_pushed += cnt;
    }

    // Verify strict Mode A Append-Only invariants under 10-way concurrent stress!
    let push_metrics = store.metrics();
    assert_eq!(
        push_metrics.put_conflicts, 0,
        "Mode A MUST have 0 lock/put conflicts under 10-node concurrent push"
    );
    assert_eq!(
        push_metrics.conditional_puts, 0,
        "Mode A daily push MUST use 0 conditional puts"
    );
    assert_eq!(
        push_metrics.deletes, 0,
        "Mode A daily push MUST issue 0 deletes"
    );
    assert_eq!(
        push_metrics.exists_calls, 0,
        "Mode A push MUST issue 0 remote exists() calls"
    );
    assert!(total_events_pushed >= NUM_NODES * ROUNDS);

    // Now have ALL 10 nodes pull concurrently and verify 100% deterministic convergence!
    let mut pull_tasks = Vec::with_capacity(NUM_NODES);
    for node in nodes {
        pull_tasks.push(tokio::spawn(async move {
            let pull_rep = node
                .engine
                .pull_and_apply(
                    &node.db,
                    &node.cas,
                    &node.clock,
                    "origin",
                    HydrationMode::OnDemand,
                )
                .await
                .unwrap();

            // Second incremental pull immediately after must fast-skip with 0 new events!
            let noop_rep = node
                .engine
                .pull_and_apply(
                    &node.db,
                    &node.cas,
                    &node.clock,
                    "origin",
                    HydrationMode::OnDemand,
                )
                .await
                .unwrap();
            assert_eq!(noop_rep.events_pulled, 0);
            assert_eq!(noop_rep.packs_downloaded, 0);

            (node, pull_rep)
        }));
    }

    let mut converged_nodes = Vec::with_capacity(NUM_NODES);
    for h in pull_tasks {
        let (node, _rep) = h.await.unwrap();
        converged_nodes.push(node);
    }

    type HeadSummary = (String, u64, Option<String>);
    type NodeDigest = BTreeMap<String, (String, Vec<HeadSummary>, BTreeSet<String>)>;

    // Build canonical state digest from node 0 and assert ALL 10 nodes match 100%!
    let snapshot_node_state = |n: &TestNode| -> NodeDigest {
        let sessions = n
            .db
            .list_sessions(&SessionListFilter {
                limit: 100,
                ..Default::default()
            })
            .unwrap();
        let mut state: NodeDigest = BTreeMap::new();
        for item in sessions {
            let sid = item.session.session_id;
            let heads: Vec<(String, u64, Option<String>)> = n
                .db
                .list_heads(sid)
                .unwrap()
                .into_iter()
                .map(|h| {
                    (
                        h.head_id.to_string(),
                        h.turn_count,
                        h.tip_turn_hash.map(|t| t.to_string()),
                    )
                })
                .collect();
            let turns: BTreeSet<String> = n
                .db
                .list_turns_for_session(sid)
                .unwrap()
                .into_iter()
                .map(|t| t.turn_hash.to_string())
                .collect();
            state.insert(sid.to_string(), (item.session.title, heads, turns));
        }
        state
    };

    let baseline = snapshot_node_state(&converged_nodes[0]);
    assert_eq!(
        baseline.len(),
        NUM_NODES,
        "all 10 nodes' sessions must be present with zero data loss"
    );
    for (sid, (_title, heads, turns)) in &baseline {
        assert_eq!(heads.len(), 1, "session {sid} should have 1 head");
        assert_eq!(
            turns.len(),
            ROUNDS * 2,
            "session {sid} must preserve all {} turns",
            ROUNDS * 2
        );
    }

    for node in &converged_nodes[1..] {
        let state = snapshot_node_state(node);
        assert_eq!(
            state, baseline,
            "node {} failed to converge to identical session/head/turn DAG",
            node.device_id
        );
    }

    eprintln!(
        "[stress-test] 10 nodes x {ROUNDS} rounds: total_events_pushed={total_events_pushed}, puts={}, put_conflicts={}, conditional_puts={}, deletes={}, exists_calls={}, wire_uploaded={}B -> 10/10 converged",
        push_metrics.puts,
        push_metrics.put_conflicts,
        push_metrics.conditional_puts,
        push_metrics.deletes,
        push_metrics.exists_calls,
        push_metrics.bytes_uploaded,
    );
}

// ---------------------------------------------------------------------------
// 2. Long-Task 20 MiB .db x 20 Incremental Appends FastCDC Wire Traffic Test
// ---------------------------------------------------------------------------

#[tokio::test]
async fn long_task_fastcdc_cloud_wire_traffic_reduction_test() {
    let store = Arc::new(InMemoryObjectStore::new());
    let dlp = DefaultDlpScanner::new();
    let policy = DlpPolicy::default();
    let project = make_project_identity("git-fcdc1234567890ab", "long-task-fastcdc");

    let pc1 = TestNode::new("pc-long-task", store.clone(), VaultEncryptionConfig::Plaintext);
    let push_opts = PushOptions::new("pc-long-task");

    // Start with an incompressible 20 MiB simulated SQLite conversation.db
    let base_size = 20 * 1024 * 1024usize;
    let append_size = 64 * 1024usize;
    let mut db_blob = deterministic_pseudo_random_bytes(base_size, 0xCAFE_BABE_1234_5678);

    let mut turns = Vec::new();
    let mut naive_whole_file_bytes = 0u64;
    let mut total_chunks_skipped_cached = 0usize;
    let mut last_session_id = None;
    let mut last_head_id = None;

    const INCREMENTAL_APPENDS: usize = 20;

    for round in 0..=INCREMENTAL_APPENDS {
        if round > 0 {
            // Simulate realistic SQLite mutation: bump header change counter at offset 24..32
            // AND append 64 KiB of new conversation pages at the tail!
            let counter = (round as u64).to_be_bytes();
            db_blob[24..32].copy_from_slice(&counter);
            let appended =
                deterministic_pseudo_random_bytes(append_size, 0xDEAD_BEEF_0000_0000 + round as u64);
            db_blob.extend_from_slice(&appended);
        }

        naive_whole_file_bytes += db_blob.len() as u64;
        let ts = format!("2026-12-03T11:{:02}:00Z", round);
        turns.push(make_turn(
            round as u64,
            TurnRole::Assistant,
            format!("Long-running agent checkpoint turn #{round}"),
            &ts,
        ));

        let req = IngestRequest {
            device_id: "pc-long-task".to_string(),
            harness: HarnessId::Antigravity,
            conversation_id: Some("conv-long-20mb".to_string()),
            title: "20 MiB Long Agent Session".to_string(),
            project_identity_override: Some(project.clone()),
            created_at: "2026-12-03T11:00:00Z".to_string(),
            updated_at: ts,
            turns: turns.clone(),
            artifacts: vec![IngestArtifact {
                relative_path: ".huma-native/antigravity/conversation.db".to_string(),
                artifact_kind: ArtifactKind::NativeMirror,
                bytes: db_blob.clone(),
                mime_type: Some("application/x-sqlite3".to_string()),
            }],
            snapshot_kind: SnapshotKind::HeadLatest,
            ..Default::default()
        };

        let outcome =
            ingest_exported_session(&req, &pc1.db, &pc1.cas, &pc1.clock, &dlp, &policy).unwrap();
        last_session_id = Some(outcome.session_id);
        last_head_id = Some(outcome.head_id);

        let push_rep = pc1
            .engine
            .push_pending(&pc1.db, &pc1.cas, "origin", &push_opts)
            .await
            .unwrap();
        total_chunks_skipped_cached += push_rep.chunks_skipped_cached;
    }

    let metrics = store.metrics();
    let wire_ratio = metrics.bytes_uploaded as f64 / naive_whole_file_bytes as f64;
    let reduction_pct = (1.0 - wire_ratio) * 100.0;

    eprintln!(
        "[fastcdc-wire] naive_total={:.2} MiB, actual_wire_uploaded={:.2} MiB, wire_ratio={:.2}%, reduction={:.2}%, chunks_skipped_cached={}, exists_calls={}",
        naive_whole_file_bytes as f64 / (1024.0 * 1024.0),
        metrics.bytes_uploaded as f64 / (1024.0 * 1024.0),
        wire_ratio * 100.0,
        reduction_pct,
        total_chunks_skipped_cached,
        metrics.exists_calls,
    );

    assert!(
        wire_ratio < 0.30,
        "expected total uploaded wire bytes < 30% (>70% reduction), got {:.2}% ({} / {})",
        wire_ratio * 100.0,
        metrics.bytes_uploaded,
        naive_whole_file_bytes
    );
    assert_eq!(
        metrics.exists_calls, 0,
        "db.remote_objects cache MUST avoid ALL remote exists() calls"
    );
    assert!(
        total_chunks_skipped_cached > 500,
        "expected > 500 skipped cached chunks across 20 incremental appends, got {total_chunks_skipped_cached}"
    );

    // Every single packfile object on remote MUST have been uploaded exactly ONCE (0 redundant uploads!)
    let packfile_keys: Vec<String> = store
        .all_keys()
        .into_iter()
        .filter(|k| k.starts_with(layout::PACKFILES_PREFIX))
        .collect();
    assert!(!packfile_keys.is_empty());
    assert!(
        store
            .all_keys()
            .into_iter()
            .all(|k| !k.starts_with(layout::CHUNKS_PREFIX)),
        "default Plan C packfiles mode must emit zero loose v2/objects/chunks/ files"
    );
    for pk in &packfile_keys {
        assert_eq!(
            store.put_count_for_key(pk),
            1,
            "redundant upload detected for packfile key {pk}"
        );
    }

    // Verify PC 2 can pull lazily and hydrate exact final 21.25 MiB .db byte-for-byte!
    let pc2 = TestNode::new("pc-verify", store.clone(), VaultEncryptionConfig::Plaintext);
    pc2.engine
        .pull_and_apply(&pc2.db, &pc2.cas, &pc2.clock, "origin", HydrationMode::OnDemand)
        .await
        .unwrap();
    pc2.engine
        .hydrate_head_on_demand(
            &pc2.db,
            &pc2.cas,
            "origin",
            last_session_id.unwrap(),
            last_head_id.as_ref().unwrap(),
        )
        .await
        .unwrap();
    let hydrated = hydrate_head_snapshot(
        &pc2.db,
        &pc2.cas,
        last_session_id.unwrap(),
        last_head_id.as_ref().unwrap(),
    )
    .unwrap();
    let restored_db = hydrated
        .artifacts
        .iter()
        .find(|a| a.relative_path == ".huma-native/antigravity/conversation.db")
        .unwrap();
    assert!(restored_db.hydrated);
    assert_eq!(restored_db.bytes, db_blob);
}

// ---------------------------------------------------------------------------
// 3. Lazy (OnDemand) vs Eager Hydration + Immediate FTS5 Search Test
// ---------------------------------------------------------------------------

#[tokio::test]
async fn lazy_vs_eager_hydration_and_immediate_fts5_search_test() {
    let store = Arc::new(InMemoryObjectStore::new());
    let dlp = DefaultDlpScanner::new();
    let policy = DlpPolicy::default();
    let project = make_project_identity("git-1a2b3c4d5e6f7080", "lazy-hydration-proj");

    let pc1 = TestNode::new("pc-1", store.clone(), VaultEncryptionConfig::Plaintext);
    let mirror_bytes = deterministic_pseudo_random_bytes(2 * 1024 * 1024, 0x55AA_1122_3344_5566);

    let req = IngestRequest {
        device_id: "pc-1".to_string(),
        harness: HarnessId::Antigravity,
        conversation_id: Some("conv-lazy-2mb".to_string()),
        title: "分布式缓存与懒加载架构".to_string(),
        project_identity_override: Some(project),
        created_at: "2026-12-03T09:00:00Z".to_string(),
        updated_at: "2026-12-03T09:05:00Z".to_string(),
        turns: vec![
            make_turn(
                0,
                TurnRole::User,
                "请帮我设计 FastCDC 懒加载架构，避免拉取 2 MiB 二进制镜像",
                "2026-12-03T09:00:01Z",
            ),
            make_turn(
                1,
                TurnRole::Assistant,
                "Implemented OnDemandHydrationSentinel with instant FTS5 full-text search indexing.",
                "2026-12-03T09:02:00Z",
            ),
        ],
        artifacts: vec![IngestArtifact {
            relative_path: ".huma-native/antigravity/conversation.db".to_string(),
            artifact_kind: ArtifactKind::NativeMirror,
            bytes: mirror_bytes.clone(),
            mime_type: Some("application/x-sqlite3".to_string()),
        }],
        snapshot_kind: SnapshotKind::HeadLatest,
        ..Default::default()
    };

    let outcome =
        ingest_exported_session(&req, &pc1.db, &pc1.cas, &pc1.clock, &dlp, &policy).unwrap();
    pc1.engine
        .push_pending(&pc1.db, &pc1.cas, "origin", &PushOptions::new("pc-1"))
        .await
        .unwrap();

    // --- PC 2: OnDemand (Lazy) Pull ---
    let pc2 = TestNode::new("pc-2", store.clone(), VaultEncryptionConfig::Plaintext);
    let pull_lazy = pc2
        .engine
        .pull_and_apply(&pc2.db, &pc2.cas, &pc2.clock, "origin", HydrationMode::OnDemand)
        .await
        .unwrap();

    assert_eq!(pull_lazy.packs_downloaded, 1);
    assert_eq!(
        pull_lazy.chunks_downloaded, 0,
        "OnDemand mode MUST skip downloading mirror chunks"
    );
    assert_eq!(pull_lazy.turns_indexed, 2);

    let head_lazy = pc2
        .db
        .get_head(outcome.session_id, &outcome.head_id)
        .unwrap()
        .unwrap();
    assert!(head_lazy.has_native_mirror);
    assert!(
        !head_lazy.native_mirror_hydrated,
        "native_mirror_hydrated MUST be 0 before on-demand hydration"
    );

    // Verify local_chunks recorded cached_locally = false for every mirror chunk
    let snap = pc2
        .db
        .get_snapshot(head_lazy.head_snapshot_hash.as_ref().unwrap())
        .unwrap()
        .unwrap();
    let mirror_art = &snap.artifacts[0];
    assert!(!mirror_art.chunk_hashes.is_empty());
    for ch in &mirror_art.chunk_hashes {
        let rec = pc2.db.get_local_chunk(ch).unwrap().unwrap();
        assert!(!rec.cached_locally);
    }

    // Strict hydration fails with MissingObject BEFORE on-demand hydration
    let pre_err =
        hydrate_head_snapshot(&pc2.db, &pc2.cas, outcome.session_id, &outcome.head_id).unwrap_err();
    assert!(matches!(
        pre_err,
        CoreError::MissingObject { kind: "chunk", .. }
    ));

    // Turns are IMMEDIATELY searchable via SQLite FTS5 despite 0 mirror chunks downloaded!
    let fts_en = pc2
        .db
        .search_sessions_and_turns("OnDemandHydrationSentinel", 10)
        .unwrap();
    assert!(fts_en.used_fts5);
    assert_eq!(fts_en.turns.len(), 1);

    let fts_zh = pc2.db.search_sessions_and_turns("懒加载架构", 10).unwrap();
    assert!(fts_zh.used_fts5);
    assert!(!fts_zh.turns.is_empty());

    // Now trigger explicit on-demand hydration!
    let hyd_rep = pc2
        .engine
        .hydrate_head_on_demand(
            &pc2.db,
            &pc2.cas,
            "origin",
            outcome.session_id,
            &outcome.head_id,
        )
        .await
        .unwrap();
    assert_eq!(hyd_rep.chunks_fetched, mirror_art.chunk_hashes.len());
    assert_eq!(hyd_rep.chunks_already_local, 0);
    assert!(hyd_rep.native_mirror_hydrated);

    let head_after = pc2
        .db
        .get_head(outcome.session_id, &outcome.head_id)
        .unwrap()
        .unwrap();
    assert!(head_after.native_mirror_hydrated);
    for ch in &mirror_art.chunk_hashes {
        let rec = pc2.db.get_local_chunk(ch).unwrap().unwrap();
        assert!(rec.cached_locally);
    }

    let restored =
        hydrate_head_snapshot(&pc2.db, &pc2.cas, outcome.session_id, &outcome.head_id).unwrap();
    assert_eq!(restored.artifacts[0].bytes, mirror_bytes);

    // Calling hydrate_head_on_demand a second time fetches 0 new chunks (all already local!)
    let hyd_again = pc2
        .engine
        .hydrate_head_on_demand(
            &pc2.db,
            &pc2.cas,
            "origin",
            outcome.session_id,
            &outcome.head_id,
        )
        .await
        .unwrap();
    assert_eq!(hyd_again.chunks_fetched, 0);
    assert_eq!(hyd_again.chunks_already_local, mirror_art.chunk_hashes.len());

    // --- PC 3: Eager Pull ---
    let pc3 = TestNode::new("pc-3", store.clone(), VaultEncryptionConfig::Plaintext);
    let pull_eager = pc3
        .engine
        .pull_and_apply(&pc3.db, &pc3.cas, &pc3.clock, "origin", HydrationMode::Eager)
        .await
        .unwrap();
    assert_eq!(pull_eager.chunks_downloaded, mirror_art.chunk_hashes.len());
    let head_eager = pc3
        .db
        .get_head(outcome.session_id, &outcome.head_id)
        .unwrap()
        .unwrap();
    assert!(head_eager.native_mirror_hydrated);
    let restored_eager =
        hydrate_head_snapshot(&pc3.db, &pc3.cas, outcome.session_id, &outcome.head_id).unwrap();
    assert_eq!(restored_eager.artifacts[0].bytes, mirror_bytes);
}

// ---------------------------------------------------------------------------
// 4. HUMAENC2 Encrypted Vault + Wrong-Key Rejection + Plaintext-Leak Guard
// ---------------------------------------------------------------------------

#[tokio::test]
async fn humaenc2_encrypted_vault_wrong_key_and_plaintext_leak_prevention() {
    let store = Arc::new(InMemoryObjectStore::new());
    let dlp = DefaultDlpScanner::new();
    let policy = DlpPolicy::default();
    let project = make_project_identity("git-e2ee000100020003", "secret-project");
    let scope = KeyScope::Vault("personal-e2ee".to_string());

    let p1 = Arc::new(
        PassphraseKeyProvider::with_config("correct-vault-passphrase", Argon2Config::fast_for_tests())
            .unwrap(),
    );
    // Pre-provision v1 DEK so wrapped key metadata is embedded into vault.json
    let _dek = p1.active_dek(&scope).await.unwrap();
    let wrapped_metas = p1.export_key_metas();
    let enc1 = VaultEncryptionConfig::encrypted(
        p1.clone(),
        scope.clone(),
        EncTier::E2eePassphrase,
        Some("workstation-passphrase".to_string()),
    )
    .with_vault_keys(wrapped_metas.clone());

    let pc1 = TestNode::new("pc-enc-1", store.clone(), enc1);
    let secret_phrase = "CONFIDENTIAL_PROJECT_APOLLO_BLUEPRINT_991";
    let secret_mirror = b"ENCRYPTED_BINARY_MIRROR_CONTENT_XYZ".repeat(4096);

    let req = IngestRequest {
        device_id: "pc-enc-1".to_string(),
        harness: HarnessId::ClaudeCode,
        conversation_id: Some("conv-secret-1".to_string()),
        title: "Top Secret Architecture".to_string(),
        project_identity_override: Some(project.clone()),
        turns: vec![make_turn(
            0,
            TurnRole::Assistant,
            secret_phrase,
            "2026-12-03T12:00:00Z",
        )],
        artifacts: vec![IngestArtifact {
            relative_path: ".huma-native/claude-code/state.bin".to_string(),
            artifact_kind: ArtifactKind::NativeMirror,
            bytes: secret_mirror.clone(),
            mime_type: None,
        }],
        snapshot_kind: SnapshotKind::HeadLatest,
        ..Default::default()
    };

    let outcome =
        ingest_exported_session(&req, &pc1.db, &pc1.cas, &pc1.clock, &dlp, &policy).unwrap();
    pc1.engine
        .push_pending(&pc1.db, &pc1.cas, "origin", &PushOptions::new("pc-enc-1"))
        .await
        .unwrap();

    // Verify EVERY .hpack, .hchk, .hwal, and .hpak stored on remote is HUMAENC2 ciphertext & leaks zero plaintext!
    for key in store.all_keys() {
        if key.ends_with(".hpack")
            || key.ends_with(".hchk")
            || key.ends_with(".hwal")
            || key.ends_with(".hpak")
        {
            let payload = store.get(&key).await.unwrap().unwrap();
            if key.ends_with(".hpak") && key.contains("/mirror-") {
                let idx = huma_core::packfile::decode_packfile_index(&payload.bytes).unwrap();
                for span in idx.entries {
                    let slice = huma_core::packfile::extract_mirror_entry_slice(
                        &payload.bytes,
                        span.offset,
                        span.length,
                    )
                    .unwrap();
                    assert!(
                        has_humaenc2_magic(&slice),
                        "expected HUMAENC2 magic on every encrypted Mirror entry in '{key}'"
                    );
                }
            } else {
                assert!(
                    has_humaenc2_magic(&payload.bytes),
                    "expected HUMAENC2 magic on encrypted object '{key}'"
                );
            }
            assert!(
                !payload
                    .bytes
                    .windows(secret_phrase.len())
                    .any(|w| w == secret_phrase.as_bytes()),
                "plaintext leaked in encrypted remote object '{key}'!"
            );
            assert!(
                !payload
                    .bytes
                    .windows(b"ENCRYPTED_BINARY_MIRROR_CONTENT_XYZ".len())
                    .any(|w| w == b"ENCRYPTED_BINARY_MIRROR_CONTENT_XYZ"),
                "mirror plaintext leaked in encrypted remote object '{key}'!"
            );
        }
    }

    // Verify vault.json metadata
    let manifest = pc1
        .engine
        .catalog()
        .fetch_vault_manifest()
        .await
        .unwrap()
        .unwrap();
    assert_eq!(manifest.protocol_version, 2);
    assert!(manifest.encrypted);
    assert_eq!(manifest.enc_tier, Some(EncTier::E2eePassphrase));
    assert_eq!(manifest.key_hint.as_deref(), Some("workstation-passphrase"));
    assert!(!manifest.vault_keys.is_empty());

    // --- Authorized PC 2 (same passphrase, bootstrapped from vault.json wrapped keys) ---
    let p2 = Arc::new(
        PassphraseKeyProvider::with_salt_and_config(
            "correct-vault-passphrase",
            p1.salt(),
            Argon2Config::fast_for_tests(),
            manifest.vault_keys.clone(),
        )
        .unwrap(),
    );
    let enc2 = VaultEncryptionConfig::encrypted(
        p2,
        scope.clone(),
        EncTier::E2eePassphrase,
        Some("workstation-passphrase".to_string()),
    );
    let pc2 = TestNode::new("pc-enc-2", store.clone(), enc2);
    pc2.engine
        .pull_and_apply(&pc2.db, &pc2.cas, &pc2.clock, "origin", HydrationMode::Eager)
        .await
        .unwrap();

    let hits = pc2
        .db
        .search_sessions_and_turns("APOLLO_BLUEPRINT", 10)
        .unwrap();
    assert_eq!(hits.turns.len(), 1);
    let restored =
        hydrate_head_snapshot(&pc2.db, &pc2.cas, outcome.session_id, &outcome.head_id).unwrap();
    assert_eq!(restored.artifacts[0].bytes, secret_mirror);

    // --- Wrong-key PC 3 MUST be rejected ---
    let p_wrong = Arc::new(
        PassphraseKeyProvider::with_salt_and_config(
            "wrong-passphrase-attacker",
            p1.salt(),
            Argon2Config::fast_for_tests(),
            manifest.vault_keys.clone(),
        )
        .unwrap(),
    );
    let enc_wrong = VaultEncryptionConfig::encrypted(
        p_wrong,
        scope,
        EncTier::E2eePassphrase,
        None,
    );
    let pc3_wrong = TestNode::new("pc-wrong", store.clone(), enc_wrong);
    let err_pull = pc3_wrong
        .engine
        .pull_and_apply(
            &pc3_wrong.db,
            &pc3_wrong.cas,
            &pc3_wrong.clock,
            "origin",
            HydrationMode::OnDemand,
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err_pull, StorageError::Auth(_)),
        "expected Auth error on wrong passphrase, got {err_pull:?}"
    );

    // --- Plaintext-leak prevention: unencrypted PC 4 MUST NEVER push or pull ---
    let pc4_plain = TestNode::new("pc-plain", store.clone(), VaultEncryptionConfig::Plaintext);
    let leak_req = IngestRequest {
        device_id: "pc-plain".to_string(),
        harness: HarnessId::Codex,
        title: "Accidental plaintext".to_string(),
        project_identity_override: Some(project),
        turns: vec![make_turn(
            0,
            TurnRole::User,
            "MUST_NEVER_LEAK_PLAINTEXT",
            "2026-12-03T12:10:00Z",
        )],
        ..Default::default()
    };
    ingest_exported_session(
        &leak_req,
        &pc4_plain.db,
        &pc4_plain.cas,
        &pc4_plain.clock,
        &dlp,
        &policy,
    )
    .unwrap();

    let puts_before = store.metrics().puts;
    let err_push = pc4_plain
        .engine
        .push_pending(
            &pc4_plain.db,
            &pc4_plain.cas,
            "origin",
            &PushOptions::new("pc-plain"),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err_push, StorageError::Auth(_)),
        "expected Auth guard rejecting plaintext push to encrypted vault, got {err_push:?}"
    );
    assert_eq!(
        store.metrics().puts,
        puts_before,
        "ZERO remote objects may be written when plaintext client attempts to push into encrypted vault"
    );

    let err_plain_pull = pc4_plain
        .engine
        .pull_and_apply(
            &pc4_plain.db,
            &pc4_plain.cas,
            &pc4_plain.clock,
            "origin",
            HydrationMode::OnDemand,
        )
        .await
        .unwrap_err();
    assert!(matches!(err_plain_pull, StorageError::Auth(_)));
}

// ---------------------------------------------------------------------------
// 5. Explicit Compact (Dry-Run & Live) + Cold PC 3 Bootstrap + 7-Day Grace GC
// ---------------------------------------------------------------------------

#[tokio::test]
async fn explicit_compact_and_seven_day_grace_period_gc_test() {
    let store = Arc::new(InMemoryObjectStore::new());
    let dlp = DefaultDlpScanner::new();
    let policy = DlpPolicy::default();
    let project = make_project_identity("git-c01ac70000000001", "compact-gc-proj");

    let pc1 = TestNode::new("pc-1", store.clone(), VaultEncryptionConfig::Plaintext);
    let pc2 = TestNode::new("pc-2", store.clone(), VaultEncryptionConfig::Plaintext);

    // PC 1 pushes 2 WAL segments (turns 0, 1 + artifact A)
    let mut r1 = IngestRequest {
        device_id: "pc-1".to_string(),
        harness: HarnessId::Antigravity,
        conversation_id: Some("conv-gc-1".to_string()),
        title: "Compact & GC Session 1".to_string(),
        project_identity_override: Some(project.clone()),
        turns: vec![make_turn(
            0,
            TurnRole::User,
            "pre-compact turn 0",
            "2026-12-01T10:00:00Z",
        )],
        artifacts: vec![IngestArtifact {
            relative_path: "live-artifact.txt".to_string(),
            artifact_kind: ArtifactKind::User,
            bytes: b"live chunk payload referenced by epoch".to_vec(),
            mime_type: Some("text/plain".to_string()),
        }],
        ..Default::default()
    };
    let out1 = ingest_exported_session(&r1, &pc1.db, &pc1.cas, &pc1.clock, &dlp, &policy).unwrap();
    let legacy_pc1 = PushOptions::new("pc-1").with_use_packfiles(false);
    let legacy_pc2 = PushOptions::new("pc-2").with_use_packfiles(false);
    pc1.engine
        .push_pending(&pc1.db, &pc1.cas, "origin", &legacy_pc1)
        .await
        .unwrap();

    r1.turns.push(make_turn(
        1,
        TurnRole::Assistant,
        "pre-compact turn 1",
        "2026-12-01T10:01:00Z",
    ));
    ingest_exported_session(&r1, &pc1.db, &pc1.cas, &pc1.clock, &dlp, &policy).unwrap();
    pc1.engine
        .push_pending(&pc1.db, &pc1.cas, "origin", &legacy_pc1)
        .await
        .unwrap();

    // PC 2 pushes 1 WAL segment (another session)
    let r2 = IngestRequest {
        device_id: "pc-2".to_string(),
        harness: HarnessId::ClaudeCode,
        conversation_id: Some("conv-gc-2".to_string()),
        title: "Compact & GC Session 2".to_string(),
        project_identity_override: Some(project.clone()),
        turns: vec![make_turn(
            0,
            TurnRole::User,
            "pc-2 pre-compact turn",
            "2026-12-01T10:02:00Z",
        )],
        ..Default::default()
    };
    ingest_exported_session(&r2, &pc2.db, &pc2.cas, &pc2.clock, &dlp, &policy).unwrap();
    pc2.engine
        .push_pending(&pc2.db, &pc2.cas, "origin", &legacy_pc2)
        .await
        .unwrap();

    let pre_compact_wals: Vec<String> = store
        .all_keys()
        .into_iter()
        .filter(|k| k.ends_with(".hwal"))
        .collect();
    assert_eq!(pre_compact_wals.len(), 3);

    let catalog = pc1.engine.catalog();

    // --- Compact Dry-Run (ZERO remote writes!) ---
    let dry_compact = catalog
        .compact_explicit(CompactOptions {
            dry_run: true,
            zstd_level: 9,
            min_wal_segments: 1,
        })
        .await
        .unwrap();
    assert!(dry_compact.dry_run);
    assert!(dry_compact.epoch_id.is_some());
    assert_eq!(dry_compact.wal_segments_compacted, 3);
    assert!(dry_compact.bytes_written > 0);
    assert!(
        store.list_prefix(layout::EPOCHS_PREFIX).await.unwrap().is_empty(),
        "compact dry_run MUST write zero epoch objects"
    );

    // --- Compact Live (Zstd level 9, NEVER deletes WALs!) ---
    let live_compact = catalog
        .compact_explicit(CompactOptions {
            dry_run: false,
            zstd_level: 9,
            min_wal_segments: 1,
        })
        .await
        .unwrap();
    assert!(!live_compact.dry_run);
    assert!(live_compact.epoch_id.is_some());
    assert_eq!(live_compact.wal_segments_compacted, 3);
    assert_eq!(
        store.list_prefix(layout::EPOCHS_PREFIX).await.unwrap().len(),
        1
    );
    assert_eq!(
        store.metrics().deletes,
        0,
        "compact_explicit MUST NEVER delete WAL segments (ADR-7)"
    );

    // PC 1 pushes a post-epoch TAIL WAL segment
    r1.turns.push(make_turn(
        2,
        TurnRole::User,
        "post-compact tail WAL turn 2",
        "2026-12-03T10:05:00Z",
    ));
    ingest_exported_session(&r1, &pc1.db, &pc1.cas, &pc1.clock, &dlp, &policy).unwrap();
    pc1.engine
        .push_pending(&pc1.db, &pc1.cas, "origin", &legacy_pc1)
        .await
        .unwrap();

    let all_wals_now: Vec<String> = store
        .all_keys()
        .into_iter()
        .filter(|k| k.ends_with(".hwal"))
        .collect();
    assert_eq!(all_wals_now.len(), 4);
    let tail_wal = all_wals_now
        .iter()
        .find(|k| !pre_compact_wals.contains(k))
        .unwrap()
        .clone();

    // --- Brand-new PC 3 bootstraps cleanly from `.hepoch` + tail WAL ---
    let pc3 = TestNode::new("pc-3", store.clone(), VaultEncryptionConfig::Plaintext);
    let pull_pc3 = pc3
        .engine
        .pull_and_apply(&pc3.db, &pc3.cas, &pc3.clock, "origin", HydrationMode::Eager)
        .await
        .unwrap();
    assert_eq!(pull_pc3.turns_indexed, 4); // 3 turns in session 1 + 1 turn in session 2
    assert_eq!(pc3.db.count_sessions(None).unwrap(), 2);
    assert_eq!(
        pc3.db.list_turns_for_session(out1.session_id).unwrap().len(),
        3
    );
    let ep_cursor = pc3
        .db
        .get_sync_cursor("origin", "epoch", "latest")
        .unwrap()
        .expect("PC 3 must persist epoch_cursor after cold start");
    assert_eq!(ep_cursor.cursor_value, live_compact.epoch_id.unwrap());

    // --- Set up 7-day grace-period GC scenario ---
    let now = Utc::now();
    let ten_days_ago = (now - ChronoDuration::days(10)).to_rfc3339();
    let two_days_ago = (now - ChronoDuration::days(2)).to_rfc3339();

    // 2 compacted WALs -> 10 days old (EXPIRED -> should be deleted)
    // 1 compacted WAL  -> 2 days old (WITHIN 7-day grace -> MUST be preserved!)
    // 1 tail WAL       -> now (UNCOMPACTED -> MUST be preserved!)
    let expired_wals = vec![pre_compact_wals[0].clone(), pre_compact_wals[1].clone()];
    let within_grace_wal = pre_compact_wals[2].clone();
    for k in &expired_wals {
        assert!(store.set_last_modified(k, ten_days_ago.clone()));
    }
    assert!(store.set_last_modified(&within_grace_wal, two_days_ago.clone()));

    // Backdate ALL live chunks to 10 days ago to prove live chunks are NEVER deleted regardless of age!
    let live_chunk_keys: Vec<String> = store
        .all_keys()
        .into_iter()
        .filter(|k| k.starts_with(layout::CHUNKS_PREFIX))
        .collect();
    assert!(!live_chunk_keys.is_empty());
    for lk in &live_chunk_keys {
        assert!(store.set_last_modified(lk, ten_days_ago.clone()));
    }

    // Plant 2 orphan chunks (unreferenced by epoch or any WAL):
    // 1) expired orphan (10 days old -> MUST be deleted)
    // 2) recent orphan (2 days old -> within 7-day grace -> MUST be preserved!)
    let expired_orphan_hash = hash_chunk(b"orphan-chunk-expired-10-days-old");
    let expired_orphan_key = layout::chunk_key(&expired_orphan_hash);
    store
        .put(
            &expired_orphan_key,
            vec![0xAA; 2048],
            PutOptions::default(),
        )
        .await
        .unwrap();
    assert!(store.set_last_modified(&expired_orphan_key, ten_days_ago.clone()));

    let fresh_orphan_hash = hash_chunk(b"orphan-chunk-fresh-2-days-old");
    let fresh_orphan_key = layout::chunk_key(&fresh_orphan_hash);
    store
        .put(&fresh_orphan_key, vec![0xBB; 1024], PutOptions::default())
        .await
        .unwrap();
    assert!(store.set_last_modified(&fresh_orphan_key, two_days_ago.clone()));

    // --- GC Dry-Run (ZERO deletes!) ---
    let deletes_before = store.metrics().deletes;
    let gc_dry = catalog
        .gc_explicit(GcOptions {
            dry_run: true,
            grace_period_days: 7,
            prune_old_wals: true,
            prune_orphan_chunks: true,
        })
        .await
        .unwrap();
    assert!(gc_dry.dry_run);
    assert_eq!(gc_dry.wals_deleted, 2);
    assert_eq!(gc_dry.chunks_deleted, 1);
    assert_eq!(gc_dry.skipped_within_grace, 2); // 1 within-grace WAL + 1 within-grace orphan chunk
    assert!(gc_dry.bytes_reclaimed >= 2048);
    assert_eq!(
        store.metrics().deletes,
        deletes_before,
        "GC dry_run MUST issue 0 deletes"
    );

    // --- GC Live ---
    let gc_live = catalog
        .gc_explicit(GcOptions {
            dry_run: false,
            grace_period_days: 7,
            prune_old_wals: true,
            prune_orphan_chunks: true,
        })
        .await
        .unwrap();
    assert!(!gc_live.dry_run);
    assert_eq!(gc_live.wals_deleted, 2);
    assert_eq!(gc_live.chunks_deleted, 1);
    assert_eq!(gc_live.skipped_within_grace, 2);
    assert_eq!(gc_live.bytes_reclaimed, gc_dry.bytes_reclaimed);

    // Verify exact post-GC state on remote store:
    for k in &expired_wals {
        assert!(!store.exists(k).await.unwrap(), "expired WAL {k} should be deleted");
    }
    assert!(
        store.exists(&within_grace_wal).await.unwrap(),
        "within-grace WAL must be preserved"
    );
    assert!(
        store.exists(&tail_wal).await.unwrap(),
        "uncompacted tail WAL must be preserved"
    );
    assert!(
        !store.exists(&expired_orphan_key).await.unwrap(),
        "expired orphan chunk should be deleted"
    );
    assert!(
        store.exists(&fresh_orphan_key).await.unwrap(),
        "within-grace orphan chunk must be preserved"
    );
    for lk in &live_chunk_keys {
        assert!(
            store.exists(lk).await.unwrap(),
            "old LIVE chunk {lk} must NEVER be deleted by GC"
        );
    }

    // Verify a brand-new PC 4 STILL bootstraps and hydrates 100% cleanly after GC!
    let pc4 = TestNode::new("pc-4", store.clone(), VaultEncryptionConfig::Plaintext);
    pc4.engine
        .pull_and_apply(&pc4.db, &pc4.cas, &pc4.clock, "origin", HydrationMode::Eager)
        .await
        .unwrap();
    assert_eq!(pc4.db.count_sessions(None).unwrap(), 2);
    let hyd4 = hydrate_head_snapshot(&pc4.db, &pc4.cas, out1.session_id, &out1.head_id).unwrap();
    assert_eq!(
        hyd4.artifacts[0].bytes,
        b"live chunk payload referenced by epoch"
    );
}

// ---------------------------------------------------------------------------
// 6. P0 Regression: Offline Device Recovers GC'd WALs via Newer Epoch 2
// ---------------------------------------------------------------------------

#[tokio::test]
async fn offline_device_recovers_gcd_wals_via_newer_epoch_with_zero_data_loss() {
    let store = Arc::new(InMemoryObjectStore::new());
    let dlp = DefaultDlpScanner::new();
    let policy = DlpPolicy::default();
    let project = make_project_identity("git-e00c000200000001", "epoch-advance-proj");

    let pc1 = TestNode::new("pc-1", store.clone(), VaultEncryptionConfig::Plaintext);
    let pc2 = TestNode::new("pc-2", store.clone(), VaultEncryptionConfig::Plaintext);
    let push_pc1 = PushOptions::new("pc-1");

    // PC 1 pushes wal_1..wal_3 (turns 0, 1, 2)
    let mut s1_req = IngestRequest {
        device_id: "pc-1".to_string(),
        harness: HarnessId::Antigravity,
        conversation_id: Some("conv-epoch-1".to_string()),
        title: "Epoch Advance Session 1".to_string(),
        project_identity_override: Some(project.clone()),
        turns: vec![make_turn(
            0,
            TurnRole::User,
            "wal_1 initial prompt",
            "2026-12-01T08:00:00Z",
        )],
        ..Default::default()
    };
    let s1_out = ingest_exported_session(&s1_req, &pc1.db, &pc1.cas, &pc1.clock, &dlp, &policy).unwrap();
    pc1.engine
        .push_pending(&pc1.db, &pc1.cas, "origin", &push_pc1)
        .await
        .unwrap();

    s1_req.turns.push(make_turn(
        1,
        TurnRole::Assistant,
        "wal_2 reply",
        "2026-12-01T08:01:00Z",
    ));
    ingest_exported_session(&s1_req, &pc1.db, &pc1.cas, &pc1.clock, &dlp, &policy).unwrap();
    pc1.engine
        .push_pending(&pc1.db, &pc1.cas, "origin", &push_pc1)
        .await
        .unwrap();

    s1_req.turns.push(make_turn(
        2,
        TurnRole::User,
        "wal_3 follow-up",
        "2026-12-01T08:02:00Z",
    ));
    ingest_exported_session(&s1_req, &pc1.db, &pc1.cas, &pc1.clock, &dlp, &policy).unwrap();
    pc1.engine
        .push_pending(&pc1.db, &pc1.cas, "origin", &push_pc1)
        .await
        .unwrap();

    // PC 1 compacts Epoch 1 (covering wal_1..wal_3)
    let ep1 = pc1
        .engine
        .catalog()
        .compact_explicit(CompactOptions {
            dry_run: false,
            zstd_level: 3,
            min_wal_segments: 1,
        })
        .await
        .unwrap();
    let ep1_id = ep1.epoch_id.expect("Epoch 1 must be created");

    // PC 2 syncs at Epoch 1 (persisting epoch_cursor = Some(ep1_id) and writer_cursors["pc-1"] = wal_3)
    pc2.engine
        .pull_and_apply(&pc2.db, &pc2.cas, &pc2.clock, "origin", HydrationMode::Eager)
        .await
        .unwrap();
    assert_eq!(
        pc2.db
            .get_sync_cursor("origin", "epoch", "latest")
            .unwrap()
            .unwrap()
            .cursor_value,
        ep1_id
    );
    assert_eq!(
        pc2.db.list_turns_for_session(s1_out.session_id).unwrap().len(),
        3
    );

    // --- PC 2 goes offline for >7 days ---
    // PC 1 pushes wal_4 (turn 3 + artifact) and wal_5 (turn 4 + second session)
    let wal4_artifact = b"critical artifact added in wal_4 while pc-2 was offline".to_vec();
    s1_req.turns.push(make_turn(
        3,
        TurnRole::Assistant,
        "wal_4 turn written while pc-2 offline",
        "2026-12-02T09:00:00Z",
    ));
    s1_req.artifacts = vec![IngestArtifact {
        relative_path: "offline-gap.txt".to_string(),
        artifact_kind: ArtifactKind::User,
        bytes: wal4_artifact.clone(),
        mime_type: Some("text/plain".to_string()),
    }];
    ingest_exported_session(&s1_req, &pc1.db, &pc1.cas, &pc1.clock, &dlp, &policy).unwrap();
    pc1.engine
        .push_pending(&pc1.db, &pc1.cas, "origin", &push_pc1)
        .await
        .unwrap();

    s1_req.turns.push(make_turn(
        4,
        TurnRole::User,
        "wal_5 turn written while pc-2 offline",
        "2026-12-02T09:05:00Z",
    ));
    ingest_exported_session(&s1_req, &pc1.db, &pc1.cas, &pc1.clock, &dlp, &policy).unwrap();
    let s2_req = IngestRequest {
        device_id: "pc-1".to_string(),
        harness: HarnessId::ClaudeCode,
        conversation_id: Some("conv-epoch-2-only".to_string()),
        title: "Offline-Window Session 2".to_string(),
        project_identity_override: Some(project.clone()),
        turns: vec![make_turn(
            0,
            TurnRole::User,
            "wal_5 brand new session during pc-2 offline window",
            "2026-12-02T09:06:00Z",
        )],
        ..Default::default()
    };
    let s2_out = ingest_exported_session(&s2_req, &pc1.db, &pc1.cas, &pc1.clock, &dlp, &policy).unwrap();
    pc1.engine
        .push_pending(&pc1.db, &pc1.cas, "origin", &push_pc1)
        .await
        .unwrap();

    // PC 1 compacts Epoch 2 (incorporating wal_4..wal_5)
    let ep2 = pc1
        .engine
        .catalog()
        .compact_explicit(CompactOptions {
            dry_run: false,
            zstd_level: 3,
            min_wal_segments: 1,
        })
        .await
        .unwrap();
    let ep2_id = ep2.epoch_id.expect("Epoch 2 must be created");
    assert_ne!(ep2_id, ep1_id);

    // Backdate ALL WAL segments (wal_1..wal_5) past the 7-day grace period and run GC
    let ten_days_ago = (Utc::now() - ChronoDuration::days(10)).to_rfc3339();
    let all_wals: Vec<String> = store
        .all_keys()
        .into_iter()
        .filter(|k| k.ends_with(".hwal"))
        .collect();
    assert_eq!(all_wals.len(), 5);
    for wal_key in &all_wals {
        assert!(store.set_last_modified(wal_key, ten_days_ago.clone()));
    }

    let gc_rep = pc1
        .engine
        .catalog()
        .gc_explicit(GcOptions {
            dry_run: false,
            grace_period_days: 7,
            prune_old_wals: true,
            prune_orphan_chunks: true,
        })
        .await
        .unwrap();
    assert_eq!(gc_rep.wals_deleted, 5);
    assert!(
        store
            .all_keys()
            .into_iter()
            .all(|k| !k.ends_with(".hwal")),
        "all wal_1..wal_5 segments must have been GC'd before PC 2 returns"
    );

    // --- PC 2 returns and pulls ---
    // Must detect Epoch 2 != persisted Epoch 1 and recover 100% of wal_4..wal_5 with ZERO event loss!
    pc2.engine
        .pull_and_apply(&pc2.db, &pc2.cas, &pc2.clock, "origin", HydrationMode::Eager)
        .await
        .unwrap();

    assert_eq!(
        pc2.db
            .get_sync_cursor("origin", "epoch", "latest")
            .unwrap()
            .unwrap()
            .cursor_value,
        ep2_id,
        "PC 2 must advance epoch_cursor to Epoch 2"
    );
    assert_eq!(
        pc2.db.count_sessions(None).unwrap(),
        2,
        "PC 2 must recover Session 2 created in wal_5"
    );
    assert_eq!(
        pc2.db.list_turns_for_session(s1_out.session_id).unwrap().len(),
        5,
        "PC 2 must recover all 5 turns of Session 1 (including wal_4 and wal_5)"
    );
    assert_eq!(
        pc2.db.list_turns_for_session(s2_out.session_id).unwrap().len(),
        1,
        "PC 2 must recover Session 2 turn from wal_5"
    );
    let hyd = hydrate_head_snapshot(&pc2.db, &pc2.cas, s1_out.session_id, &s1_out.head_id).unwrap();
    assert_eq!(hyd.artifacts[0].bytes, wal4_artifact);

    // Immediate subsequent pull must NOT re-download Epoch 2 (cursor already matches!)
    let gets_before = store.metrics().gets;
    let noop_pull = pc2
        .engine
        .pull_and_apply(&pc2.db, &pc2.cas, &pc2.clock, "origin", HydrationMode::OnDemand)
        .await
        .unwrap();
    assert_eq!(noop_pull.events_pulled, 0);
    // Only writer cursor.json GET is allowed; Epoch 2 must NOT be re-downloaded!
    assert!(
        store.metrics().gets <= gets_before + 1,
        "unchanged epoch_cursor should skip downloading Epoch 2"
    );

    // Subsequent wal_6 pushed after Epoch 2 is still pulled incrementally
    s1_req.turns.push(make_turn(
        5,
        TurnRole::Assistant,
        "wal_6 post-epoch-2 incremental turn",
        "2026-12-03T10:00:00Z",
    ));
    ingest_exported_session(&s1_req, &pc1.db, &pc1.cas, &pc1.clock, &dlp, &policy).unwrap();
    pc1.engine
        .push_pending(&pc1.db, &pc1.cas, "origin", &push_pc1)
        .await
        .unwrap();

    pc2.engine
        .pull_and_apply(&pc2.db, &pc2.cas, &pc2.clock, "origin", HydrationMode::OnDemand)
        .await
        .unwrap();
    assert_eq!(
        pc2.db.list_turns_for_session(s1_out.session_id).unwrap().len(),
        6
    );
}

// ---------------------------------------------------------------------------
// 7. P1 Regression: Failed .hwal PUT + Chunk GC -> Retry Re-Uploads Chunks
// ---------------------------------------------------------------------------

#[tokio::test]
async fn failed_wal_put_followed_by_chunk_gc_reuploads_chunks_on_retry() {
    use huma_storage::{ObjectMeta, ObjectPayload, ProviderStorageQuota, PutReceipt, RemoteKind, StorageResult, VerifyReport};
    use std::sync::atomic::{AtomicBool, Ordering};

    struct FailWalPutStore {
        inner: Arc<InMemoryObjectStore>,
        fail_wal_put: AtomicBool,
    }

    #[async_trait::async_trait]
    impl ObjectStore for FailWalPutStore {
        fn kind(&self) -> RemoteKind {
            self.inner.kind()
        }
        fn supports_conditional_put(&self) -> bool {
            self.inner.supports_conditional_put()
        }
        async fn verify(&self) -> StorageResult<VerifyReport> {
            self.inner.verify().await
        }
        async fn get(&self, key: &str) -> StorageResult<Option<ObjectPayload>> {
            self.inner.get(key).await
        }
        async fn get_range(
            &self,
            key: &str,
            offset: u64,
            length: u64,
        ) -> StorageResult<Option<Vec<u8>>> {
            self.inner.get_range(key, offset, length).await
        }
        async fn put(&self, key: &str, bytes: Vec<u8>, opts: PutOptions) -> StorageResult<PutReceipt> {
            if key.ends_with(".hwal") && self.fail_wal_put.load(Ordering::SeqCst) {
                return Err(StorageError::Transport("injected .hwal PUT failure".to_string()));
            }
            self.inner.put(key, bytes, opts).await
        }
        async fn exists(&self, key: &str) -> StorageResult<bool> {
            self.inner.exists(key).await
        }
        async fn list_prefix(&self, prefix: &str) -> StorageResult<Vec<ObjectMeta>> {
            self.inner.list_prefix(prefix).await
        }
        async fn delete(&self, key: &str) -> StorageResult<()> {
            self.inner.delete(key).await
        }
        async fn storage_quota(&self) -> StorageResult<Option<ProviderStorageQuota>> {
            self.inner.storage_quota().await
        }
    }

    let inner = Arc::new(InMemoryObjectStore::new());
    let flaky = Arc::new(FailWalPutStore {
        inner: inner.clone(),
        fail_wal_put: AtomicBool::new(true),
    });

    let dlp = DefaultDlpScanner::new();
    let policy = DlpPolicy::default();
    let project = make_project_identity("git-fa11000000000001", "wal-retry-proj");

    let pc1 = TestNode::new("pc-1", flaky.clone(), VaultEncryptionConfig::Plaintext);
    let artifact_bytes = b"payload that must be re-uploaded after failed wal put + gc".repeat(64);
    let req = IngestRequest {
        device_id: "pc-1".to_string(),
        harness: HarnessId::Antigravity,
        conversation_id: Some("conv-retry-1".to_string()),
        title: "Retry After Failed WAL PUT".to_string(),
        project_identity_override: Some(project),
        turns: vec![make_turn(
            0,
            TurnRole::User,
            "first turn with artifact",
            "2026-12-03T10:00:00Z",
        )],
        artifacts: vec![IngestArtifact {
            relative_path: "artifact.bin".to_string(),
            artifact_kind: ArtifactKind::NativeMirror,
            bytes: artifact_bytes.clone(),
            mime_type: Some("application/octet-stream".to_string()),
        }],
        ..Default::default()
    };
    let out = ingest_exported_session(&req, &pc1.db, &pc1.cas, &pc1.clock, &dlp, &policy).unwrap();

    // 1. First push uploads packfiles but FAILS on `.hwal` PUT!
    let err = pc1
        .engine
        .push_pending(&pc1.db, &pc1.cas, "origin", &PushOptions::new("pc-1"))
        .await
        .unwrap_err();
    assert!(matches!(err, StorageError::Transport(_)));

    // Verify packfiles were uploaded as unreferenced orphans (0 .hwal written)
    let orphan_packfiles: Vec<String> = inner
        .all_keys()
        .into_iter()
        .filter(|k| k.starts_with(layout::PACKFILES_PREFIX))
        .collect();
    assert!(!orphan_packfiles.is_empty());
    assert!(inner.all_keys().into_iter().all(|k| !k.ends_with(".hwal")));

    // 2. Simulate another device running GC after grace period -> deletes those orphan packfiles!
    let ten_days_ago = (Utc::now() - ChronoDuration::days(10)).to_rfc3339();
    for pk in &orphan_packfiles {
        assert!(inner.set_last_modified(pk, ten_days_ago.clone()));
    }
    let gc_catalog = ModeACatalog::new(inner.clone());
    let gc = gc_catalog
        .gc_explicit(GcOptions {
            dry_run: false,
            grace_period_days: 7,
            prune_old_wals: true,
            prune_orphan_chunks: true,
        })
        .await
        .unwrap();
    assert_eq!(gc.packfiles_deleted, orphan_packfiles.len());
    for pk in &orphan_packfiles {
        assert!(
            !inner.exists(pk).await.unwrap(),
            "orphan packfile {pk} should be deleted"
        );
    }

    // 3. Re-enable WAL PUTs and retry on the SAME in-process `ModeACatalog`!
    // Must re-upload the deleted packfiles rather than skipping via stale `known_remote_keys`!
    flaky.fail_wal_put.store(false, Ordering::SeqCst);
    let push_ok = pc1
        .engine
        .push_pending(&pc1.db, &pc1.cas, "origin", &PushOptions::new("pc-1"))
        .await
        .unwrap();
    assert!(push_ok.events_pushed >= 1);
    let reuploaded_packfiles: Vec<String> = inner
        .all_keys()
        .into_iter()
        .filter(|k| k.starts_with(layout::PACKFILES_PREFIX))
        .collect();
    assert_eq!(
        reuploaded_packfiles.len(),
        orphan_packfiles.len(),
        "packfiles MUST have been re-uploaded on retry after failed WAL PUT"
    );

    // 4. PC 2 pulls eagerly and hydrates the artifact byte-for-byte with zero dangling refs!
    let pc2 = TestNode::new("pc-2", inner.clone(), VaultEncryptionConfig::Plaintext);
    pc2.engine
        .pull_and_apply(&pc2.db, &pc2.cas, &pc2.clock, "origin", HydrationMode::Eager)
        .await
        .unwrap();
    let hydrated = hydrate_head_snapshot(&pc2.db, &pc2.cas, out.session_id, &out.head_id).unwrap();
    assert_eq!(hydrated.artifacts[0].bytes, artifact_bytes);
}

// ---------------------------------------------------------------------------
// 8. P2-2 Regression: Superseded WAL Without Valid last_modified Preserved by GC
// ---------------------------------------------------------------------------

#[tokio::test]
async fn gc_preserves_superseded_wals_with_missing_or_unparseable_last_modified() {
    use huma_storage::{ObjectMeta, ObjectPayload, ProviderStorageQuota, PutReceipt, RemoteKind, StorageResult, VerifyReport};
    use std::sync::Mutex;

    struct CustomLastModifiedStore {
        inner: Arc<InMemoryObjectStore>,
        overrides: Mutex<BTreeMap<String, Option<String>>>,
    }

    #[async_trait::async_trait]
    impl ObjectStore for CustomLastModifiedStore {
        fn kind(&self) -> RemoteKind {
            self.inner.kind()
        }
        fn supports_conditional_put(&self) -> bool {
            self.inner.supports_conditional_put()
        }
        async fn verify(&self) -> StorageResult<VerifyReport> {
            self.inner.verify().await
        }
        async fn get(&self, key: &str) -> StorageResult<Option<ObjectPayload>> {
            self.inner.get(key).await
        }
        async fn get_range(
            &self,
            key: &str,
            offset: u64,
            length: u64,
        ) -> StorageResult<Option<Vec<u8>>> {
            self.inner.get_range(key, offset, length).await
        }
        async fn put(&self, key: &str, bytes: Vec<u8>, opts: PutOptions) -> StorageResult<PutReceipt> {
            self.inner.put(key, bytes, opts).await
        }
        async fn exists(&self, key: &str) -> StorageResult<bool> {
            self.inner.exists(key).await
        }
        async fn list_prefix(&self, prefix: &str) -> StorageResult<Vec<ObjectMeta>> {
            let mut items = self.inner.list_prefix(prefix).await?;
            let map = self.overrides.lock().unwrap();
            for item in &mut items {
                if let Some(ov) = map.get(&item.key) {
                    item.last_modified = ov.clone();
                }
            }
            Ok(items)
        }
        async fn delete(&self, key: &str) -> StorageResult<()> {
            self.inner.delete(key).await
        }
        async fn storage_quota(&self) -> StorageResult<Option<ProviderStorageQuota>> {
            self.inner.storage_quota().await
        }
    }

    let inner = Arc::new(InMemoryObjectStore::new());
    let wrapped = Arc::new(CustomLastModifiedStore {
        inner: inner.clone(),
        overrides: Mutex::new(BTreeMap::new()),
    });

    let dlp = DefaultDlpScanner::new();
    let policy = DlpPolicy::default();
    let project = make_project_identity("git-9c00000000000002", "gc-missing-ts-proj");
    let pc1 = TestNode::new("pc-1", wrapped.clone(), VaultEncryptionConfig::Plaintext);

    // Push 2 WAL segments
    let mut req = IngestRequest {
        device_id: "pc-1".to_string(),
        harness: HarnessId::Codex,
        conversation_id: Some("conv-gc-ts".to_string()),
        title: "GC Missing Timestamp".to_string(),
        project_identity_override: Some(project),
        turns: vec![make_turn(0, TurnRole::User, "turn 0", "2026-12-01T00:00:00Z")],
        ..Default::default()
    };
    ingest_exported_session(&req, &pc1.db, &pc1.cas, &pc1.clock, &dlp, &policy).unwrap();
    pc1.engine
        .push_pending(&pc1.db, &pc1.cas, "origin", &PushOptions::new("pc-1"))
        .await
        .unwrap();

    req.turns.push(make_turn(
        1,
        TurnRole::Assistant,
        "turn 1",
        "2026-12-01T00:01:00Z",
    ));
    ingest_exported_session(&req, &pc1.db, &pc1.cas, &pc1.clock, &dlp, &policy).unwrap();
    pc1.engine
        .push_pending(&pc1.db, &pc1.cas, "origin", &PushOptions::new("pc-1"))
        .await
        .unwrap();

    // Compact both WALs into Epoch 1 so both are superseded
    pc1.engine
        .catalog()
        .compact_explicit(CompactOptions {
            dry_run: false,
            zstd_level: 3,
            min_wal_segments: 1,
        })
        .await
        .unwrap();

    let wals: Vec<String> = inner
        .all_keys()
        .into_iter()
        .filter(|k| k.ends_with(".hwal"))
        .collect();
    assert_eq!(wals.len(), 2);

    // Clear last_modified on WAL 0 and set an unparseable timestamp on WAL 1
    {
        let mut ov = wrapped.overrides.lock().unwrap();
        ov.insert(wals[0].clone(), None);
        ov.insert(wals[1].clone(), Some("not-a-valid-timestamp".to_string()));
    }

    // Even when `now` is 30 days in the future (well past parsed_wal.hlc_max.physical_ms!),
    // GC must conservatively treat missing/unparseable `last_modified` as within grace.
    let future_now = Utc::now() + ChronoDuration::days(30);
    let rep = pc1
        .engine
        .catalog()
        .gc_explicit_at(
            GcOptions {
                dry_run: false,
                grace_period_days: 7,
                prune_old_wals: true,
                prune_orphan_chunks: false,
            },
            future_now,
        )
        .await
        .unwrap();

    assert_eq!(rep.wals_deleted, 0);
    assert_eq!(rep.skipped_within_grace, 2);
    for w in &wals {
        assert!(inner.exists(w).await.unwrap(), "WAL {w} must be preserved");
    }
}

// ---------------------------------------------------------------------------
// 9. Cloud Sync Speedup: Concurrent Epochs+Writers Listing & Zero Idle cursor.json GETs
// ---------------------------------------------------------------------------

#[tokio::test]
async fn pull_lists_epochs_and_writers_concurrently_with_zero_idle_cursor_gets() {
    use huma_storage::{
        ObjectMeta, ObjectPayload, ProviderStorageQuota, PutReceipt, RemoteKind, StorageResult,
        VerifyReport,
    };
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::sync::Barrier;

    struct ConcurrentListProbeStore {
        inner: Arc<InMemoryObjectStore>,
        barrier_enabled: AtomicBool,
        list_barrier: Arc<Barrier>,
    }

    #[async_trait::async_trait]
    impl ObjectStore for ConcurrentListProbeStore {
        fn kind(&self) -> RemoteKind {
            self.inner.kind()
        }
        fn supports_conditional_put(&self) -> bool {
            self.inner.supports_conditional_put()
        }
        async fn verify(&self) -> StorageResult<VerifyReport> {
            self.inner.verify().await
        }
        async fn get(&self, key: &str) -> StorageResult<Option<ObjectPayload>> {
            self.inner.get(key).await
        }
        async fn get_range(
            &self,
            key: &str,
            offset: u64,
            length: u64,
        ) -> StorageResult<Option<Vec<u8>>> {
            self.inner.get_range(key, offset, length).await
        }
        async fn put(&self, key: &str, bytes: Vec<u8>, opts: PutOptions) -> StorageResult<PutReceipt> {
            self.inner.put(key, bytes, opts).await
        }
        async fn exists(&self, key: &str) -> StorageResult<bool> {
            self.inner.exists(key).await
        }
        async fn list_prefix(&self, prefix: &str) -> StorageResult<Vec<ObjectMeta>> {
            if self.barrier_enabled.load(Ordering::SeqCst)
                && (prefix == layout::EPOCHS_PREFIX || prefix == layout::WRITERS_PREFIX)
            {
                // Both `v2/epochs/` and `v2/writers/` MUST arrive concurrently via `tokio::try_join!`.
                // If called sequentially, this 2-party barrier will time out and fail the test.
                tokio::time::timeout(Duration::from_secs(2), self.list_barrier.wait())
                    .await
                    .expect("pull_events_detailed must list epochs and writers concurrently");
            }
            self.inner.list_prefix(prefix).await
        }
        async fn delete(&self, key: &str) -> StorageResult<()> {
            self.inner.delete(key).await
        }
        async fn storage_quota(&self) -> StorageResult<Option<ProviderStorageQuota>> {
            self.inner.storage_quota().await
        }
    }

    let inner = Arc::new(InMemoryObjectStore::new());
    let probe = Arc::new(ConcurrentListProbeStore {
        inner: inner.clone(),
        barrier_enabled: AtomicBool::new(false),
        list_barrier: Arc::new(Barrier::new(2)),
    });

    let dlp = DefaultDlpScanner::new();
    let policy = DlpPolicy::default();
    let project = make_project_identity("git-50eed00000000001", "concurrent-pull-proj");

    // Seed 3 distinct writer devices so `v2/writers/` has 3 `cursor.json` files + 3 `.hwal` files.
    let mut writers = Vec::new();
    for idx in 1..=3usize {
        let dev = format!("writer-{idx}");
        let node = TestNode::new(&dev, inner.clone(), VaultEncryptionConfig::Plaintext);
        let req = IngestRequest {
            device_id: dev.clone(),
            harness: HarnessId::Codex,
            conversation_id: Some(format!("conv-speed-{idx}")),
            title: format!("Speed Session {idx}"),
            project_identity_override: Some(project.clone()),
            turns: vec![make_turn(
                0,
                TurnRole::User,
                format!("initial turn from {dev}"),
                &format!("2026-12-04T01:0{idx}:00Z"),
            )],
            ..Default::default()
        };
        ingest_exported_session(&req, &node.db, &node.cas, &node.clock, &dlp, &policy).unwrap();
        node.engine
            .push_pending(&node.db, &node.cas, "origin", &PushOptions::new(&dev))
            .await
            .unwrap();
        writers.push(node);
    }

    // Reader catches up on initial cold pull (warming `verified_vault` + persisting all 3 writer watermarks).
    let reader = TestNode::new("reader-1", probe.clone(), VaultEncryptionConfig::Plaintext);
    probe.barrier_enabled.store(true, Ordering::SeqCst);
    let cold_pull = reader
        .engine
        .pull_and_apply(
            &reader.db,
            &reader.cas,
            &reader.clock,
            "origin",
            HydrationMode::OnDemand,
        )
        .await
        .unwrap();
    assert_eq!(cold_pull.turns_indexed, 3);

    // Idle incremental pull:
    // 1. Still proves concurrent `v2/epochs/` + `v2/writers/` listing via the 2-party Barrier.
    // 2. Issues STRICTLY ZERO `get()` calls (no `cursor.json` GETs for any of the 3 writers!).
    let gets_before_idle = inner.metrics().gets;
    let idle_pull = reader
        .engine
        .pull_and_apply(
            &reader.db,
            &reader.cas,
            &reader.clock,
            "origin",
            HydrationMode::OnDemand,
        )
        .await
        .unwrap();
    assert_eq!(idle_pull.events_pulled, 0);
    assert_eq!(
        inner.metrics().gets,
        gets_before_idle,
        "idle incremental pull MUST issue 0 remote GETs (skipping all cursor.json reads)"
    );

    // Active incremental pull: writer-1 pushes 1 new WAL segment -> reader pulls ONLY that new
    // WAL (+ its packfile), without reading `cursor.json` for writers 1, 2, or 3.
    let new_req = IngestRequest {
        device_id: "writer-1".to_string(),
        harness: HarnessId::Codex,
        conversation_id: Some("conv-speed-new".to_string()),
        title: "Incremental Speed Session".to_string(),
        project_identity_override: Some(project),
        turns: vec![make_turn(
            0,
            TurnRole::User,
            "new incremental turn from writer-1",
            "2026-12-04T02:00:00Z",
        )],
        ..Default::default()
    };
    ingest_exported_session(
        &new_req,
        &writers[0].db,
        &writers[0].cas,
        &writers[0].clock,
        &dlp,
        &policy,
    )
    .unwrap();
    writers[0]
        .engine
        .push_pending(
            &writers[0].db,
            &writers[0].cas,
            "origin",
            &PushOptions::new("writer-1"),
        )
        .await
        .unwrap();

    let gets_before_active = inner.metrics().gets;
    let active_pull = reader
        .engine
        .pull_and_apply(
            &reader.db,
            &reader.cas,
            &reader.clock,
            "origin",
            HydrationMode::OnDemand,
        )
        .await
        .unwrap();
    assert_eq!(active_pull.turns_indexed, 1);
    // Exactly 2 GETs: 1 new `.hwal` + 1 new `Text` `.hpak` (0 `cursor.json` GETs!).
    assert_eq!(
        inner.metrics().gets - gets_before_active,
        2,
        "active incremental pull should only GET the new WAL and its text packfile, not cursor.json"
    );
}
