//! Integration tests for wave-checkpointed, low-memory streaming Mode A pull,
//! monotonic [`PullProgress`] reporting, mid-pull failure durability & clean resume,
//! epoch + tail WAL compatibility, legacy loose objects, and `sync_with_progress_and_pull`.

use huma_core::cas::LocalCasStore;
use huma_core::db::{SessionListFilter, V2Database};
use huma_core::dlp::DefaultDlpScanner;
use huma_core::fingerprint::ProjectIdentity;
use huma_core::hlc::HlcClock;
use huma_core::ids::{HarnessId, ProjectId};
use huma_core::ingest::{
    hydrate_head_snapshot, ingest_exported_session, IngestArtifact, IngestRequest, IngestTurn,
};
use huma_core::model::{
    ArtifactKind, ProjectKind, SnapshotKind, TurnRole, TurnStatus, TurnType,
};
use huma_core::traits::DlpPolicy;
use huma_storage::{
    CompactOptions, HydrationMode, InMemoryObjectStore, ModeACatalog, ModeACatalogOptions,
    ModeASyncEngine, ObjectMeta, ObjectPayload, ObjectStore, ProviderStorageQuota, PullProgress,
    PushOptions, PushProgress, PutOptions, PutReceipt, RemoteKind, StorageError, StorageResult,
    SyncCatalog, VaultEncryptionConfig, VerifyReport,
};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

fn make_project(id: &str, name: &str) -> ProjectIdentity {
    ProjectIdentity {
        project_id: ProjectId::new(id).unwrap(),
        name: name.to_string(),
        kind: ProjectKind::Git,
        root_path: None,
        git_root_commit: Some("5555555555555555555555555555555555555555".to_string()),
        git_remote_url: Some(format!("github.com/huma-streaming-pull/{name}")),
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

#[derive(Debug, Clone)]
struct RecordedBatch {
    keys: Vec<String>,
}

/// Fault-injecting wrapper around [`InMemoryObjectStore`] that tracks all `get_many` batches and
/// can fail the N-th non-WAL `get_many` call to simulate mid-pull network interruptions on wave K.
struct FaultyPullStore {
    inner: Arc<InMemoryObjectStore>,
    kind: RemoteKind,
    get_many_calls: Mutex<Vec<RecordedBatch>>,
    non_wal_batch_counter: AtomicUsize,
    fail_on_non_wal_batch: AtomicUsize,
}

impl FaultyPullStore {
    fn new(kind: RemoteKind) -> Self {
        Self {
            inner: Arc::new(InMemoryObjectStore::new()),
            kind,
            get_many_calls: Mutex::new(Vec::new()),
            non_wal_batch_counter: AtomicUsize::new(0),
            fail_on_non_wal_batch: AtomicUsize::new(0),
        }
    }

    fn reset_tracking(&self) {
        self.get_many_calls.lock().unwrap().clear();
        self.non_wal_batch_counter.store(0, Ordering::SeqCst);
    }

    /// Causes the `n`-th (1-based) non-WAL `get_many` call to return `StorageError::Transport`.
    /// Pass `0` to disable fault injection.
    fn fail_on_nth_object_batch(&self, n: usize) {
        self.fail_on_non_wal_batch.store(n, Ordering::SeqCst);
    }

    fn recorded_batches(&self) -> Vec<RecordedBatch> {
        self.get_many_calls.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl ObjectStore for FaultyPullStore {
    fn kind(&self) -> RemoteKind {
        self.kind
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

    async fn get_many(
        &self,
        keys: &[String],
        concurrency: usize,
    ) -> StorageResult<HashMap<String, Option<ObjectPayload>>> {
        self.get_many_calls.lock().unwrap().push(RecordedBatch {
            keys: keys.to_vec(),
        });

        let is_wal_batch = !keys.is_empty() && keys.iter().all(|k| k.ends_with(".hwal"));
        if !is_wal_batch && !keys.is_empty() {
            let call_num = self.non_wal_batch_counter.fetch_add(1, Ordering::SeqCst) + 1;
            let fail_at = self.fail_on_non_wal_batch.load(Ordering::SeqCst);
            if fail_at > 0 && call_num == fail_at {
                return Err(StorageError::Transport(format!(
                    "simulated mid-pull network failure on object batch #{call_num}"
                )));
            }
        }

        self.inner.get_many(keys, concurrency).await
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

    async fn put_many(
        &self,
        items: Vec<(String, Vec<u8>, PutOptions)>,
        concurrency: usize,
    ) -> StorageResult<Vec<PutReceipt>> {
        self.inner.put_many(items, concurrency).await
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

fn assert_monotonic_pull_progress(events: &[PullProgress]) {
    assert!(!events.is_empty(), "expected at least one PullProgress event");
    assert_eq!(
        events[0].stage, "listing",
        "first PullProgress stage must be 'listing', got {:?}",
        events[0]
    );

    let allowed_stages = ["listing", "downloading-wal", "downloading-packs", "applying"];
    for (idx, ev) in events.iter().enumerate() {
        assert!(
            allowed_stages.contains(&ev.stage.as_str()),
            "unexpected stage '{}' at index {idx}",
            ev.stage
        );
        assert!(
            ev.completed_waves <= ev.total_waves,
            "completed_waves ({}) > total_waves ({}) at index {idx}",
            ev.completed_waves,
            ev.total_waves
        );
        assert!(
            ev.completed_objects <= ev.total_objects,
            "completed_objects ({}) > total_objects ({}) at index {idx}",
            ev.completed_objects,
            ev.total_objects
        );
        assert!(
            ev.downloaded_bytes <= ev.total_bytes,
            "downloaded_bytes ({}) > total_bytes ({}) at index {idx}",
            ev.downloaded_bytes,
            ev.total_bytes
        );

        if idx > 0 {
            let prev = &events[idx - 1];
            assert!(
                ev.completed_waves >= prev.completed_waves,
                "completed_waves regressed from {} to {} at index {idx}",
                prev.completed_waves,
                ev.completed_waves
            );
            assert!(
                ev.total_waves >= prev.total_waves,
                "total_waves regressed from {} to {} at index {idx}",
                prev.total_waves,
                ev.total_waves
            );
            assert!(
                ev.completed_objects >= prev.completed_objects,
                "completed_objects regressed from {} to {} at index {idx}",
                prev.completed_objects,
                ev.completed_objects
            );
            assert!(
                ev.total_objects >= prev.total_objects,
                "total_objects regressed from {} to {} at index {idx}",
                prev.total_objects,
                ev.total_objects
            );
            assert!(
                ev.downloaded_bytes >= prev.downloaded_bytes,
                "downloaded_bytes regressed from {} to {} at index {idx}",
                prev.downloaded_bytes,
                ev.downloaded_bytes
            );
            assert!(
                ev.total_bytes >= prev.total_bytes,
                "total_bytes regressed from {} to {} at index {idx}",
                prev.total_bytes,
                ev.total_bytes
            );
            assert!(
                ev.pulled_events >= prev.pulled_events,
                "pulled_events regressed from {} to {} at index {idx}",
                prev.pulled_events,
                ev.pulled_events
            );
            assert!(
                ev.pulled_sessions >= prev.pulled_sessions,
                "pulled_sessions regressed from {} to {} at index {idx}",
                prev.pulled_sessions,
                ev.pulled_sessions
            );
            assert!(
                ev.pulled_turns >= prev.pulled_turns,
                "pulled_turns regressed from {} to {} at index {idx}",
                prev.pulled_turns,
                ev.pulled_turns
            );
            assert!(
                ev.remote_devices >= prev.remote_devices,
                "remote_devices regressed from {} to {} at index {idx}",
                prev.remote_devices,
                ev.remote_devices
            );
        }
    }
}

// ---------------------------------------------------------------------------
// 1. Multi-wave streaming pull: monotonic progress + live wave-by-wave SQLite commits
// ---------------------------------------------------------------------------

#[tokio::test]
async fn streaming_multi_wave_pull_emits_monotonic_progress_and_commits_sessions_live_per_wave() {
    let store = Arc::new(FaultyPullStore::new(RemoteKind::Rclone));
    let dlp = DefaultDlpScanner::new();
    let policy = DlpPolicy::default();
    let project = make_project("git-5000000000000001", "streaming-progress");

    // Two remote writers push 40 + 30 = 70 separate waves -> 70 `.hwal` + 70 Text `.hpak` + 70 Mirror `.hpak`.
    for (writer_idx, (writer_id, count)) in [("writer-mac-a", 40usize), ("writer-win-b", 30usize)]
        .iter()
        .enumerate()
    {
        let tmp = tempfile::tempdir().unwrap();
        let db = V2Database::open(tmp.path().join("index.db")).unwrap();
        let cas = LocalCasStore::open(tmp.path()).unwrap();
        let clock = HlcClock::for_device(writer_id);
        let engine = ModeASyncEngine::new(Arc::new(ModeACatalog::new(store.clone())));

        for i in 0..*count {
            let blob_body: String = (0..180)
                .map(|ln| format!("pub fn stream_blob_{writer_idx}_{i:02}_{ln:03}() -> usize {{ {ln} }}\n"))
                .collect();
            assert!(blob_body.len() > 4096);

            let ts = format!("2026-12-05T04:{:02}:{:02}Z", writer_idx * 30 + (i / 2), (i % 2) * 30);
            let req = IngestRequest {
                device_id: (*writer_id).to_string(),
                harness: HarnessId::ClaudeCode,
                conversation_id: Some(format!("stream-conv-{writer_idx}-{i:03}")),
                title: format!("Streaming Session {writer_id} #{i:03}"),
                project_identity_override: Some(project.clone()),
                created_at: ts.clone(),
                updated_at: ts.clone(),
                turns: vec![make_turn(
                    0,
                    TurnRole::Assistant,
                    format!("STREAM_SENTINEL_{writer_idx}_{i:03}\n```rust\n{blob_body}```"),
                    &ts,
                )],
                artifacts: vec![IngestArtifact {
                    artifact_kind: ArtifactKind::NativeMirror,
                    relative_path: format!("mirror-{writer_idx}-{i:03}.bin"),
                    mime_type: Some("application/octet-stream".to_string()),
                    bytes: vec![((writer_idx * 50 + i) & 0xff) as u8; 1024],
                }],
                snapshot_kind: SnapshotKind::HeadLatest,
                ..Default::default()
            };
            ingest_exported_session(&req, &db, &cas, &clock, &dlp, &policy).unwrap();
            engine
                .push_pending(&db, &cas, "origin", &PushOptions::new(*writer_id))
                .await
                .unwrap();
        }
    }

    store.reset_tracking();

    let dst_tmp = tempfile::tempdir().unwrap();
    let dst_db_path = dst_tmp.path().join("index.db");
    let dst_db = V2Database::open(&dst_db_path).unwrap();
    let dst_cas = LocalCasStore::open(dst_tmp.path()).unwrap();
    let dst_clock = HlcClock::for_device("macbook-streaming-reader");
    let dst_engine = ModeASyncEngine::new(Arc::new(ModeACatalog::with_options(
        store.clone(),
        VaultEncryptionConfig::Plaintext,
        ModeACatalogOptions {
            concurrency: 8,
            ..ModeACatalogOptions::default()
        },
    )));

    // Record every PullProgress AND observe live committed SQLite session counts at each wave!
    let progress_log: Arc<Mutex<Vec<PullProgress>>> = Arc::new(Mutex::new(Vec::new()));
    let live_db_counts: Arc<Mutex<Vec<(usize, usize, usize)>>> = Arc::new(Mutex::new(Vec::new()));
    let progress_log_cb = progress_log.clone();
    let live_db_counts_cb = live_db_counts.clone();
    let observer_db_path = dst_db_path.clone();

    let rep = dst_engine
        .pull_and_apply_with_progress(
            &dst_db,
            &dst_cas,
            &dst_clock,
            "origin",
            HydrationMode::OnDemand,
            Some(Arc::new(move |p: PullProgress| {
                // Whenever a wave starts downloading packs after an earlier wave completed,
                // verify SQLite ALREADY durably holds the earlier wave's sessions & cursors!
                if p.stage == "downloading-packs" && p.completed_waves > 0 {
                    let reader = V2Database::open(&observer_db_path).unwrap();
                    let session_cnt = reader
                        .list_sessions(&SessionListFilter {
                            limit: 200,
                            ..Default::default()
                        })
                        .unwrap()
                        .len();
                    let cursor_cnt = reader.list_sync_cursors("origin").unwrap().len();
                    live_db_counts_cb
                        .lock()
                        .unwrap()
                        .push((p.completed_waves, session_cnt, cursor_cnt));
                }
                progress_log_cb.lock().unwrap().push(p);
            })),
        )
        .await
        .unwrap();

    assert_eq!(rep.packs_downloaded, 70);
    assert_eq!(rep.chunks_downloaded, 70); // 70 disaggregated TurnBlobs, 0 Mirror chunks in OnDemand!
    assert_eq!(rep.heads_advanced, 70);
    assert_eq!(rep.turns_indexed, 70);

    let events = progress_log.lock().unwrap().clone();
    assert_monotonic_pull_progress(&events);

    // Must visit all 4 lifecycle stages.
    assert!(events.iter().any(|e| e.stage == "listing"));
    assert!(events.iter().any(|e| e.stage == "downloading-wal"));
    assert!(events.iter().any(|e| e.stage == "downloading-packs"));
    assert!(events.iter().any(|e| e.stage == "applying"));

    // Verify exact final PullProgress snapshot & camelCase JSON contract.
    let last = events.last().unwrap();
    assert_eq!(last.stage, "applying");
    assert_eq!(last.total_waves, 3); // 32 + 32 + 6
    assert_eq!(last.completed_waves, 3);
    assert_eq!(last.completed_objects, 140); // 70 WALs + 70 Text packfiles
    assert_eq!(last.total_objects, 140);
    assert!(last.downloaded_bytes > 0);
    assert_eq!(last.downloaded_bytes, last.total_bytes);
    assert_eq!(last.pulled_events, rep.events_pulled);
    assert_eq!(last.pulled_sessions, 70);
    assert_eq!(last.pulled_turns, 70);
    assert_eq!(last.remote_devices, 2);

    let json = serde_json::to_value(last).unwrap();
    for field in [
        "stage",
        "completedWaves",
        "totalWaves",
        "completedObjects",
        "totalObjects",
        "downloadedBytes",
        "totalBytes",
        "pulledEvents",
        "pulledSessions",
        "pulledTurns",
        "remoteDevices",
    ] {
        assert!(
            json.get(field).is_some(),
            "PullProgress JSON missing camelCase field '{field}': {json}"
        );
    }

    // LIVE WAVE COMMIT CHECK: before wave 2 downloaded, SQLite already had 32 sessions;
    // before wave 3 downloaded, SQLite already had 64 sessions!
    let live_obs = live_db_counts.lock().unwrap().clone();
    assert_eq!(
        live_obs.len(),
        2,
        "expected live SQLite observations before wave 2 and wave 3, got {live_obs:?}"
    );
    assert_eq!(live_obs[0].0, 1);
    assert_eq!(live_obs[0].1, 32, "wave 1 must already be committed in SQLite before wave 2 downloads");
    assert!(live_obs[0].2 >= 1, "wave 1 must already have persisted sync_cursors");
    assert_eq!(live_obs[1].0, 2);
    assert_eq!(live_obs[1].1, 64, "wave 2 must already be committed in SQLite before wave 3 downloads");

    // Verify ZERO Mirror `.hpak` files were touched in OnDemand mode!
    let batches = store.recorded_batches();
    assert!(
        batches
            .iter()
            .flat_map(|b| b.keys.iter())
            .all(|k| !k.contains("/mirror-")),
        "OnDemand streaming pull must never download Mirror packfiles"
    );
}

// ---------------------------------------------------------------------------
// 2. Mid-pull failure on wave 2 preserves wave 1 sessions & cursors, retry resumes cleanly
// ---------------------------------------------------------------------------

#[tokio::test]
async fn streaming_pull_mid_failure_on_wave_2_preserves_wave_1_checkpoint_and_resumes_cleanly() {
    let store = Arc::new(FaultyPullStore::new(RemoteKind::GDrive));
    let dlp = DefaultDlpScanner::new();
    let policy = DlpPolicy::default();
    let project = make_project("git-5000000000000002", "checkpoint-resume");

    // 2 writers x 35 waves = 70 WALs + 70 Text `.hpak`s -> 3 waves (32 + 32 + 6).
    for (writer_idx, writer_id) in ["writer-alpha", "writer-beta"].iter().enumerate() {
        let tmp = tempfile::tempdir().unwrap();
        let db = V2Database::open(tmp.path().join("index.db")).unwrap();
        let cas = LocalCasStore::open(tmp.path()).unwrap();
        let clock = HlcClock::for_device(writer_id);
        let engine = ModeASyncEngine::new(Arc::new(ModeACatalog::new(store.clone())));

        for i in 0..35usize {
            let ts = format!("2026-12-05T05:{:02}:{:02}Z", i, writer_idx * 10);
            let req = IngestRequest {
                device_id: (*writer_id).to_string(),
                harness: HarnessId::Codex,
                conversation_id: Some(format!("resume-conv-{writer_idx}-{i:03}")),
                title: format!("Resume Session {writer_id} #{i:03}"),
                project_identity_override: Some(project.clone()),
                created_at: ts.clone(),
                updated_at: ts.clone(),
                turns: vec![make_turn(
                    0,
                    TurnRole::User,
                    format!("RESUME_SENTINEL_{writer_id}_{i:03}"),
                    &ts,
                )],
                snapshot_kind: SnapshotKind::HeadLatest,
                ..Default::default()
            };
            ingest_exported_session(&req, &db, &cas, &clock, &dlp, &policy).unwrap();
            engine
                .push_pending(&db, &cas, "origin", &PushOptions::new(*writer_id))
                .await
                .unwrap();
        }
    }

    // Run 1: inject network error on the 2nd packfile batch (wave 2)!
    store.reset_tracking();
    store.fail_on_nth_object_batch(2);

    let dst_tmp = tempfile::tempdir().unwrap();
    let dst_db = V2Database::open(dst_tmp.path().join("index.db")).unwrap();
    let dst_cas = LocalCasStore::open(dst_tmp.path()).unwrap();
    let dst_clock = HlcClock::for_device("macbook-resume-reader");
    let dst_engine = ModeASyncEngine::new(Arc::new(ModeACatalog::new(store.clone())));

    let run1_progress: Arc<Mutex<Vec<PullProgress>>> = Arc::new(Mutex::new(Vec::new()));
    let run1_progress_cb = run1_progress.clone();
    let err = dst_engine
        .pull_and_apply_with_progress(
            &dst_db,
            &dst_cas,
            &dst_clock,
            "origin",
            HydrationMode::OnDemand,
            Some(Arc::new(move |p| run1_progress_cb.lock().unwrap().push(p))),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, StorageError::Transport(ref msg) if msg.contains("batch #2")),
        "expected simulated wave-2 transport error, got {err:?}"
    );

    // Immediately after wave-2 failure: wave 1's 32 sessions MUST already be durably in SQLite!
    let sessions_after_fail = dst_db
        .list_sessions(&SessionListFilter {
            limit: 200,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        sessions_after_fail.len(),
        32,
        "wave 1 (32 sessions) must remain durably committed in SQLite after wave 2 fails"
    );

    let cursors_after_fail = dst_db.list_sync_cursors("origin").unwrap();
    assert!(
        !cursors_after_fail.is_empty(),
        "sync_cursors must already be persisted for wave 1"
    );

    let run1_events = run1_progress.lock().unwrap().clone();
    assert_monotonic_pull_progress(&run1_events);
    assert_eq!(
        run1_events.iter().map(|e| e.completed_waves).max(),
        Some(1)
    );
    assert_eq!(
        run1_events.iter().map(|e| e.pulled_sessions).max(),
        Some(32)
    );

    let run1_batches = store.recorded_batches();
    // Run 1 issued: [0] 70 WALs, [1] 32 wave-1 packfiles (succeeded), [2] 32 wave-2 packfiles (failed)
    assert_eq!(run1_batches.len(), 3);
    let wave1_packfiles: HashSet<String> = run1_batches[1].keys.iter().cloned().collect();
    assert_eq!(wave1_packfiles.len(), 32);

    // Run 2: clear fault injection and resume!
    store.fail_on_nth_object_batch(0);
    store.reset_tracking();

    let run2_progress: Arc<Mutex<Vec<PullProgress>>> = Arc::new(Mutex::new(Vec::new()));
    let run2_progress_cb = run2_progress.clone();
    let rep2 = dst_engine
        .pull_and_apply_with_progress(
            &dst_db,
            &dst_cas,
            &dst_clock,
            "origin",
            HydrationMode::OnDemand,
            Some(Arc::new(move |p| run2_progress_cb.lock().unwrap().push(p))),
        )
        .await
        .unwrap();

    // Run 2 MUST ONLY pull the remaining 38 sessions (32 + 6)!
    assert_eq!(rep2.packs_downloaded, 38);
    assert_eq!(rep2.heads_advanced, 38);
    assert_eq!(rep2.turns_indexed, 38);

    let run2_batches = store.recorded_batches();
    // [0] remaining 38 WALs, [1] wave 2 (32 packfiles), [2] wave 3 (6 packfiles)
    assert_eq!(
        run2_batches.len(),
        3,
        "retry must issue 1 WAL batch (38) + 2 packfile waves (32+6), got {run2_batches:?}"
    );
    assert_eq!(run2_batches[0].keys.len(), 38);
    assert_eq!(run2_batches[1].keys.len(), 32);
    assert_eq!(run2_batches[2].keys.len(), 6);

    // ZERO wave-1 packfiles may be re-downloaded on resume!
    for key in run2_batches[1].keys.iter().chain(run2_batches[2].keys.iter()) {
        assert!(
            !wave1_packfiles.contains(key),
            "retry redundantly re-downloaded wave-1 packfile {key}"
        );
    }

    let run2_events = run2_progress.lock().unwrap().clone();
    assert_monotonic_pull_progress(&run2_events);
    let run2_last = run2_events.last().unwrap();
    assert_eq!(run2_last.completed_waves, 2);
    assert_eq!(run2_last.total_waves, 2);
    assert_eq!(run2_last.pulled_sessions, 38);

    // Final SQLite database MUST contain all 70 sessions & searchable FTS5 turns from both writers!
    let final_sessions = dst_db
        .list_sessions(&SessionListFilter {
            limit: 200,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(final_sessions.len(), 70);
    for sentinel in [
        "RESUME_SENTINEL_writer-alpha_000",
        "RESUME_SENTINEL_writer-alpha_034",
        "RESUME_SENTINEL_writer-beta_000",
        "RESUME_SENTINEL_writer-beta_034",
    ] {
        let hits = dst_db.search_sessions_and_turns(sentinel, 5).unwrap();
        assert!(!hits.turns.is_empty(), "missing FTS hit for {sentinel}");
    }

    // Run 3: completely caught up -> ZERO WAL or packfile downloads!
    store.reset_tracking();
    let rep3 = dst_engine
        .pull_and_apply_with_progress(
            &dst_db,
            &dst_cas,
            &dst_clock,
            "origin",
            HydrationMode::OnDemand,
            None,
        )
        .await
        .unwrap();
    assert_eq!(rep3.events_pulled, 0);
    assert_eq!(rep3.packs_downloaded, 0);
    assert!(store.recorded_batches().is_empty());
}

// ---------------------------------------------------------------------------
// 3. Epoch baseline + multi-wave tail WALs + `sync_with_progress_and_pull`
// ---------------------------------------------------------------------------

#[tokio::test]
async fn streaming_pull_handles_epoch_plus_tail_wals_and_bidirectional_progress_callbacks() {
    let store = Arc::new(FaultyPullStore::new(RemoteKind::S3));
    let dlp = DefaultDlpScanner::new();
    let policy = DlpPolicy::default();
    let project = make_project("git-5000000000000003", "epoch-plus-streaming-tail");

    let dev_a_tmp = tempfile::tempdir().unwrap();
    let dev_a_db = V2Database::open(dev_a_tmp.path().join("index.db")).unwrap();
    let dev_a_cas = LocalCasStore::open(dev_a_tmp.path()).unwrap();
    let dev_a_clock = HlcClock::for_device("writer-epoch-a");
    let dev_a_catalog = Arc::new(ModeACatalog::new(store.clone()));
    let dev_a_engine = ModeASyncEngine::new(dev_a_catalog.clone());

    // Push 10 sessions then compact into Epoch #1 (with L1 consolidated Text packfile).
    for i in 0..10usize {
        let ts = format!("2026-12-05T06:{:02}:00Z", i);
        let req = IngestRequest {
            device_id: "writer-epoch-a".to_string(),
            harness: HarnessId::ClaudeCode,
            conversation_id: Some(format!("epoch-conv-{i:02}")),
            title: format!("Epoch Baseline Session #{i:02}"),
            project_identity_override: Some(project.clone()),
            created_at: ts.clone(),
            updated_at: ts.clone(),
            turns: vec![make_turn(
                0,
                TurnRole::User,
                format!("EPOCH_BASE_SENTINEL_{i:02}"),
                &ts,
            )],
            snapshot_kind: SnapshotKind::HeadLatest,
            ..Default::default()
        };
        ingest_exported_session(&req, &dev_a_db, &dev_a_cas, &dev_a_clock, &dlp, &policy).unwrap();
        dev_a_engine
            .push_pending(&dev_a_db, &dev_a_cas, "origin", &PushOptions::new("writer-epoch-a"))
            .await
            .unwrap();
    }

    let compact_rep = dev_a_catalog
        .compact_explicit(CompactOptions {
            dry_run: false,
            zstd_level: 3,
            min_wal_segments: 1,
        })
        .await
        .unwrap();
    let epoch_id = compact_rep.epoch_id.expect("compact must emit epoch");

    // Push 35 tail WAL sessions AFTER Epoch #1 -> 2 tail waves (32 + 3) + 1 epoch wave = 3 waves!
    for i in 0..35usize {
        let ts = format!("2026-12-05T07:{:02}:00Z", i);
        let req = IngestRequest {
            device_id: "writer-epoch-a".to_string(),
            harness: HarnessId::ClaudeCode,
            conversation_id: Some(format!("tail-conv-{i:02}")),
            title: format!("Tail WAL Session #{i:02}"),
            project_identity_override: Some(project.clone()),
            created_at: ts.clone(),
            updated_at: ts.clone(),
            turns: vec![make_turn(
                0,
                TurnRole::User,
                format!("TAIL_WAL_SENTINEL_{i:02}"),
                &ts,
            )],
            snapshot_kind: SnapshotKind::HeadLatest,
            ..Default::default()
        };
        ingest_exported_session(&req, &dev_a_db, &dev_a_cas, &dev_a_clock, &dlp, &policy).unwrap();
        dev_a_engine
            .push_pending(&dev_a_db, &dev_a_cas, "origin", &PushOptions::new("writer-epoch-a"))
            .await
            .unwrap();
    }

    // Device B creates 1 local session of its own and runs `sync_with_progress_and_pull`!
    let dev_b_tmp = tempfile::tempdir().unwrap();
    let dev_b_db = V2Database::open(dev_b_tmp.path().join("index.db")).unwrap();
    let dev_b_cas = LocalCasStore::open(dev_b_tmp.path()).unwrap();
    let dev_b_clock = HlcClock::for_device("writer-sync-b");
    let dev_b_engine = ModeASyncEngine::new(Arc::new(ModeACatalog::new(store.clone())));

    let local_req = IngestRequest {
        device_id: "writer-sync-b".to_string(),
        harness: HarnessId::Codex,
        conversation_id: Some("local-b-conv-0".to_string()),
        title: "Device B Local Session".to_string(),
        project_identity_override: Some(project.clone()),
        created_at: "2026-12-05T08:00:00Z".to_string(),
        updated_at: "2026-12-05T08:00:00Z".to_string(),
        turns: vec![make_turn(
            0,
            TurnRole::User,
            "LOCAL_B_SENTINEL",
            "2026-12-05T08:00:00Z",
        )],
        snapshot_kind: SnapshotKind::HeadLatest,
        ..Default::default()
    };
    ingest_exported_session(&local_req, &dev_b_db, &dev_b_cas, &dev_b_clock, &dlp, &policy)
        .unwrap();

    let pull_events: Arc<Mutex<Vec<PullProgress>>> = Arc::new(Mutex::new(Vec::new()));
    let push_events: Arc<Mutex<Vec<PushProgress>>> = Arc::new(Mutex::new(Vec::new()));
    let pull_cb_log = pull_events.clone();
    let push_cb_log = push_events.clone();

    let sync_rep = dev_b_engine
        .sync_with_progress_and_pull(
            &dev_b_db,
            &dev_b_cas,
            &dev_b_clock,
            "origin",
            HydrationMode::OnDemand,
            &PushOptions::new("writer-sync-b"),
            Some(Arc::new(move |p| pull_cb_log.lock().unwrap().push(p))),
            Some(Arc::new(move |p| push_cb_log.lock().unwrap().push(p))),
        )
        .await
        .unwrap();

    assert_eq!(sync_rep.pull.heads_advanced, 45); // 10 epoch + 35 tail
    assert_eq!(sync_rep.push.packs_uploaded, 1);

    let pe = pull_events.lock().unwrap().clone();
    assert_monotonic_pull_progress(&pe);
    let pe_last = pe.last().unwrap();
    assert_eq!(pe_last.total_waves, 3); // 1 epoch wave + 2 tail waves (32 + 3)
    assert_eq!(pe_last.completed_waves, 3);
    assert_eq!(pe_last.pulled_sessions, 45);
    assert_eq!(pe_last.remote_devices, 1);

    let pushe = push_events.lock().unwrap().clone();
    assert!(
        !pushe.is_empty(),
        "sync_with_progress_and_pull must invoke on_push_progress"
    );
    assert_eq!(pushe.last().unwrap().stage, "committing");

    // Epoch cursor must be persisted accurately!
    let ep_cursor = dev_b_db
        .get_sync_cursor("origin", "epoch", "latest")
        .unwrap()
        .expect("epoch cursor must be persisted");
    assert_eq!(ep_cursor.cursor_value, epoch_id);

    // All 46 sessions (10 epoch + 35 tail + 1 local B) are present & searchable!
    assert_eq!(
        dev_b_db
            .list_sessions(&SessionListFilter {
                limit: 100,
                ..Default::default()
            })
            .unwrap()
            .len(),
        46
    );
    assert!(!dev_b_db
        .search_sessions_and_turns("EPOCH_BASE_SENTINEL_00", 5)
        .unwrap()
        .turns
        .is_empty());
    assert!(!dev_b_db
        .search_sessions_and_turns("TAIL_WAL_SENTINEL_34", 5)
        .unwrap()
        .turns
        .is_empty());
}

// ---------------------------------------------------------------------------
// 4. Legacy loose objects + Eager hydration checkpointing & resume
// ---------------------------------------------------------------------------

#[tokio::test]
async fn streaming_pull_legacy_loose_objects_and_eager_hydration_checkpoint_and_resume() {
    let store = Arc::new(FaultyPullStore::new(RemoteKind::S3));
    let dlp = DefaultDlpScanner::new();
    let policy = DlpPolicy::default();
    let project = make_project("git-5000000000000004", "legacy-loose-eager");

    let src_tmp = tempfile::tempdir().unwrap();
    let src_db = V2Database::open(src_tmp.path().join("index.db")).unwrap();
    let src_cas = LocalCasStore::open(src_tmp.path()).unwrap();
    let src_clock = HlcClock::for_device("writer-legacy");
    let src_engine = ModeASyncEngine::new(Arc::new(ModeACatalog::new(store.clone())));

    let mut expected_mirrors = Vec::new();
    // Push 20 legacy loose waves, each with 1 loose `.hpack` + 1 loose NativeMirror `.hchk` (2 objects/WAL).
    // In Eager mode (2 objects/WAL, cap 32 objects/wave) -> 16 WALs in wave 1 (32 objs) + 4 WALs in wave 2 (8 objs)!
    for i in 0..20usize {
        let ts = format!("2026-12-05T09:{:02}:00Z", i);
        let mirror_bytes = vec![(i as u8) + 11; 512];
        let req = IngestRequest {
            device_id: "writer-legacy".to_string(),
            harness: HarnessId::ClaudeCode,
            conversation_id: Some(format!("legacy-conv-{i:02}")),
            title: format!("Legacy Loose Session #{i:02}"),
            project_identity_override: Some(project.clone()),
            created_at: ts.clone(),
            updated_at: ts.clone(),
            turns: vec![make_turn(
                0,
                TurnRole::User,
                format!("LEGACY_SENTINEL_{i:02}"),
                &ts,
            )],
            artifacts: vec![IngestArtifact {
                artifact_kind: ArtifactKind::NativeMirror,
                relative_path: format!("legacy-{i:02}.bin"),
                mime_type: Some("application/octet-stream".to_string()),
                bytes: mirror_bytes.clone(),
            }],
            snapshot_kind: SnapshotKind::HeadLatest,
            ..Default::default()
        };
        let out = ingest_exported_session(&req, &src_db, &src_cas, &src_clock, &dlp, &policy).unwrap();
        expected_mirrors.push((out.session_id, out.head_id, mirror_bytes));

        src_engine
            .push_pending(
                &src_db,
                &src_cas,
                "origin",
                &PushOptions::new("writer-legacy").with_use_packfiles(false),
            )
            .await
            .unwrap();
    }

    // Wave 1 issues 2 non-WAL batches (16 loose packs + 16 loose chunks); fail on batch #3 (wave 2 loose packs)!
    store.reset_tracking();
    store.fail_on_nth_object_batch(3);

    let dst_tmp = tempfile::tempdir().unwrap();
    let dst_db = V2Database::open(dst_tmp.path().join("index.db")).unwrap();
    let dst_cas = LocalCasStore::open(dst_tmp.path()).unwrap();
    let dst_clock = HlcClock::for_device("reader-legacy-eager");
    let dst_engine = ModeASyncEngine::new(Arc::new(ModeACatalog::new(store.clone())));

    let err = dst_engine
        .pull_and_apply_with_progress(
            &dst_db,
            &dst_cas,
            &dst_clock,
            "origin",
            HydrationMode::Eager,
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, StorageError::Transport(_)));

    // Wave 1's 16 sessions + their eagerly hydrated mirror chunks MUST already be committed!
    assert_eq!(
        dst_db
            .list_sessions(&SessionListFilter {
                limit: 50,
                ..Default::default()
            })
            .unwrap()
            .len(),
        16
    );
    let (sid0, hid0, bytes0) = &expected_mirrors[0];
    let hyd0 = hydrate_head_snapshot(&dst_db, &dst_cas, *sid0, hid0).unwrap();
    assert_eq!(&hyd0.artifacts[0].bytes, bytes0);

    // Retry resumes cleanly and fetches ONLY the remaining 4 legacy sessions!
    store.fail_on_nth_object_batch(0);
    store.reset_tracking();

    let rep2 = dst_engine
        .pull_and_apply_with_progress(
            &dst_db,
            &dst_cas,
            &dst_clock,
            "origin",
            HydrationMode::Eager,
            None,
        )
        .await
        .unwrap();
    assert_eq!(rep2.packs_downloaded, 4);
    assert_eq!(rep2.chunks_downloaded, 4);
    assert_eq!(rep2.heads_advanced, 4);

    let (sid19, hid19, bytes19) = &expected_mirrors[19];
    let hyd19 = hydrate_head_snapshot(&dst_db, &dst_cas, *sid19, hid19).unwrap();
    assert_eq!(&hyd19.artifacts[0].bytes, bytes19);
}
