//! Integration tests for Issue #5:
//! - Clean `extract_rclone_error` stripping Google Drive `NOTICE:` banners
//! - Single-process batch `RcloneObjectStore::put_many` (`rclone copy`) + path safety + timeout
//! - Wave-by-wave durable SQLite checkpointing, 0-duplicate resume, `batch_limit` semantics,
//!   conservative `rclone`/`gdrive` concurrency cap, and monotonic `PushProgress` callbacks.

use huma_core::cas::LocalCasStore;
use huma_core::db::V2Database;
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
use huma_storage::mode_a::layout;
use huma_storage::{
    extract_rclone_error, HydrationMode, InMemoryObjectStore, ModeACatalog, ModeACatalogOptions,
    ModeASyncEngine, ObjectMeta, ObjectPayload, ObjectStore, ProviderStorageQuota, PushBatch,
    PushOptions, PushProgress, PutOptions, PutReceipt, RcloneConfig, RcloneObjectStore, RemoteKind,
    StorageError, StorageResult, VaultEncryptionConfig, VerifyReport,
};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn make_project_identity(id: &str, name: &str) -> ProjectIdentity {
    ProjectIdentity {
        project_id: ProjectId::new(id).unwrap(),
        name: name.to_string(),
        kind: ProjectKind::Git,
        root_path: None,
        git_root_commit: Some("2222222222222222222222222222222222222222".to_string()),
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

// ---------------------------------------------------------------------------
// 1. Clean rclone error extraction (NOTICE banner stripped, ERROR surfaced)
// ---------------------------------------------------------------------------

#[test]
fn extract_rclone_error_strips_gdrive_notice_banner_and_surfaces_real_error() {
    let stderr = "\
2026/12/04 01:23:45 NOTICE: huma-gdrive: This remote uses rclone's shared Google Drive client_id which is heavily rate-limited and deprecated. Please make your own client_id following https://rclone.org/drive/#making-your-own-client-id for much better performance and reliability across all operations.
2026/12/04 01:23:46 NOTICE: huma-gdrive: Another verbose informational banner that should never hide the root cause error message.
2026/12/04 01:23:47 ERROR : v2/objects/chunks/ab/abcd1234.hchk: Failed to copy: googleapi: Error 403: User rate limit exceeded., userRateLimitExceeded
2026/12/04 01:23:47 ERROR : Attempt 3/3 failed with 1 errors and: googleapi: Error 403: User rate limit exceeded., userRateLimitExceeded
2026/12/04 01:23:47 Failed to copy: googleapi: Error 403: User rate limit exceeded., userRateLimitExceeded
";

    let extracted = extract_rclone_error(stderr);
    assert!(
        !extracted.contains("NOTICE:"),
        "NOTICE banner must be stripped, got: {extracted}"
    );
    assert!(
        !extracted.contains("shared Google Drive client_id"),
        "Google Drive shared client_id notice must not hide real error, got: {extracted}"
    );
    assert!(
        extracted.contains("ERROR :"),
        "real ERROR line must be surfaced, got: {extracted}"
    );
    assert!(
        extracted.contains("userRateLimitExceeded"),
        "real root-cause error code must be preserved, got: {extracted}"
    );

    // Non-notice fallback without ERROR/Failed keywords still surfaces the message.
    let plain = "2026/12/04 01:23:45 NOTICE: noisy notice\n2026/12/04 01:23:45 couldn't find section in config file\n";
    let extracted_plain = extract_rclone_error(plain);
    assert_eq!(extracted_plain, "couldn't find section in config file");

    // Notice-only stderr falls back gracefully to sanitized snippet.
    let notice_only = "2026/12/04 01:23:45 NOTICE: only a notice line\n";
    let extracted_notice = extract_rclone_error(notice_only);
    assert!(extracted_notice.contains("only a notice line"));
}

// ---------------------------------------------------------------------------
// 2. RcloneObjectStore::put_many single rclone copy + staging + safety + timeout
// ---------------------------------------------------------------------------

#[cfg(unix)]
#[tokio::test]
async fn rclone_put_many_invokes_single_rclone_copy_and_stages_exact_relative_paths() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let fake_bin = dir.path().join("fake-rclone");
    let invocations_log = dir.path().join("invocations.log");
    let staged_log = dir.path().join("staged_files.log");

    // Fake rclone script logs every argv line, and on `copy` snapshots every staged relative path
    // and its contents from the staging TempDir before returning 0.
    let script = format!(
        r#"#!/bin/sh
set -eu
printf '%s\n' "$*" >> '{}'
subcmd="$1"
case "$subcmd" in
  copy)
    while [ "$#" -gt 0 ] && [ "$1" != "--" ]; do
      shift
    done
    shift # consume '--'
    src_dir="$1"
    (
      cd "$src_dir"
      find . -type f | sort | while IFS= read -r rel; do
        clean="${{rel#./}}"
        body="$(cat "$rel")"
        printf '%s=%s\n' "$clean" "$body" >> '{}'
      done
    )
    exit 0
    ;;
  rcat)
    cat >/dev/null
    exit 0
    ;;
  *)
    exit 1
    ;;
esac
"#,
        invocations_log.display(),
        staged_log.display()
    );
    std::fs::write(&fake_bin, script).unwrap();
    let mut perms = std::fs::metadata(&fake_bin).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&fake_bin, perms).unwrap();

    let store = RcloneObjectStore::new(RcloneConfig {
        remote_name: "huma-gdrive".to_string(),
        remote_path: "HumaSync".to_string(),
        rclone_bin: Some(fake_bin.to_string_lossy().into_owned()),
    })
    .unwrap();

    // 0 items -> 0 subprocess invocations
    let empty_receipts = store.put_many(Vec::new(), 4).await.unwrap();
    assert!(empty_receipts.is_empty());
    assert!(!invocations_log.exists());

    // 10 items -> EXACTLY ONE `rclone copy` invocation (not 10 `rclone rcat` calls!)
    let mut items = Vec::with_capacity(10);
    let mut expected_staged = Vec::with_capacity(10);
    for i in 0..10 {
        let key = if i < 6 {
            format!("v2/objects/chunks/{i:02}/chunk_{i:02}.hchk")
        } else {
            format!("v2/objects/packs/{i:02}/pack_{i:02}.hpack")
        };
        let payload = format!("payload-{i:02}");
        expected_staged.push(format!("{key}={payload}"));
        items.push((key, payload.into_bytes(), PutOptions::default()));
    }
    expected_staged.sort();

    let receipts = store.put_many(items, 8).await.unwrap();
    assert_eq!(receipts.len(), 10);
    for (i, r) in receipts.iter().enumerate() {
        assert_eq!(r.bytes_written, format!("payload-{i:02}").len() as u64);
        assert!(r.created);
    }

    let invocations = std::fs::read_to_string(&invocations_log).unwrap();
    let lines: Vec<&str> = invocations.lines().collect();
    assert_eq!(
        lines.len(),
        1,
        "10 files MUST invoke rclone copy ONCE, got invocations: {lines:?}"
    );
    assert!(
        lines[0].starts_with(
            "copy --transfers 8 --checkers 8 --no-traverse --no-check-dest --fast-list --retries 5 --retries-sleep 3s --low-level-retries 10 --drive-pacer-min-sleep 100ms --drive-chunk-size 8M --log-level ERROR -- "
        ),
        "unexpected rclone copy flags: {}",
        lines[0]
    );
    assert!(
        lines[0].ends_with(" huma-gdrive:HumaSync"),
        "unexpected rclone copy destination: {}",
        lines[0]
    );

    let staged_contents = std::fs::read_to_string(&staged_log).unwrap();
    let actual_staged: Vec<&str> = staged_contents.lines().collect();
    let expected_refs: Vec<&str> = expected_staged.iter().map(String::as_str).collect();
    assert_eq!(
        actual_staged, expected_refs,
        "all 10 staged relative paths and contents must match exactly"
    );

    // Single item -> calls `rcat --log-level ERROR` directly
    let single = store
        .put_many(
            vec![("v2/vault.json".to_string(), b"{}".to_vec(), PutOptions::default())],
            4,
        )
        .await
        .unwrap();
    assert_eq!(single.len(), 1);
    let invocations_after = std::fs::read_to_string(&invocations_log).unwrap();
    let lines_after: Vec<&str> = invocations_after.lines().collect();
    assert_eq!(lines_after.len(), 2);
    assert_eq!(
        lines_after[1],
        "rcat --log-level ERROR -- huma-gdrive:HumaSync/v2/vault.json"
    );

    // Path traversal & absolute keys are strictly rejected BEFORE spawning rclone
    for bad_key in ["../escape.txt", "v2/../../etc/passwd", "/etc/passwd"] {
        let err = store
            .put_many(
                vec![
                    ("v2/ok.bin".to_string(), b"ok".to_vec(), PutOptions::default()),
                    (bad_key.to_string(), b"bad".to_vec(), PutOptions::default()),
                ],
                4,
            )
            .await
            .unwrap_err();
        assert!(
            matches!(err, StorageError::InvalidConfig(_)),
            "expected InvalidConfig for '{bad_key}', got {err:?}"
        );
    }
    let final_lines: Vec<String> = std::fs::read_to_string(&invocations_log)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(
        final_lines.len(),
        2,
        "rejected bad keys must never spawn rclone"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn rclone_put_many_surfaces_clean_error_and_kills_hung_subprocess_on_timeout() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();

    // 1. Failing rclone copy emitting NOTICE banner + Google Drive 403 rate limit error
    let fail_bin = dir.path().join("fail-rclone");
    let fail_script = r#"#!/bin/sh
cat >&2 <<'EOF'
2026/12/04 01:00:00 NOTICE: huma-gdrive: This remote uses rclone's shared Google Drive client_id which is heavily rate-limited and deprecated. Please create your own client_id following https://rclone.org/drive/#making-your-own-client-id for better reliability.
2026/12/04 01:00:02 ERROR : v2/objects/chunks/aa/aaa.hchk: Failed to copy: googleapi: Error 403: User rate limit exceeded., userRateLimitExceeded
EOF
exit 1
"#;
    std::fs::write(&fail_bin, fail_script).unwrap();
    let mut perms = std::fs::metadata(&fail_bin).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&fail_bin, perms).unwrap();

    let fail_store = RcloneObjectStore::new(RcloneConfig {
        remote_name: "huma-gdrive".to_string(),
        remote_path: "HumaSync".to_string(),
        rclone_bin: Some(fail_bin.to_string_lossy().into_owned()),
    })
    .unwrap()
    .with_rate_limit_backoff(1, Vec::new());

    let err = fail_store
        .put_many(
            vec![
                ("v2/objects/chunks/aa/a.hchk".to_string(), b"a".to_vec(), PutOptions::default()),
                ("v2/objects/chunks/bb/b.hchk".to_string(), b"b".to_vec(), PutOptions::default()),
            ],
            4,
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, StorageError::QuotaOrRateLimit(_)),
        "rate limit stderr should classify as QuotaOrRateLimit, got: {err:?}"
    );
    let msg = err.to_string();
    assert!(msg.contains("userRateLimitExceeded"), "msg={msg}");
    assert!(!msg.contains("shared Google Drive client_id"), "msg={msg}");

    // 2. Hung rclone subprocess is killed cleanly on timeout
    let hang_bin = dir.path().join("hang-rclone");
    std::fs::write(&hang_bin, "#!/bin/sh\nsleep 30\n").unwrap();
    let mut hang_perms = std::fs::metadata(&hang_bin).unwrap().permissions();
    hang_perms.set_mode(0o755);
    std::fs::set_permissions(&hang_bin, hang_perms).unwrap();

    let hang_store = RcloneObjectStore::new(RcloneConfig {
        remote_name: "huma-gdrive".to_string(),
        remote_path: "HumaSync".to_string(),
        rclone_bin: Some(hang_bin.to_string_lossy().into_owned()),
    })
    .unwrap()
    .with_timeouts(Duration::from_millis(200), Duration::from_millis(200));

    let started = Instant::now();
    let timeout_err = hang_store
        .put_many(
            vec![
                ("v2/a.bin".to_string(), b"1".to_vec(), PutOptions::default()),
                ("v2/b.bin".to_string(), b"2".to_vec(), PutOptions::default()),
            ],
            4,
        )
        .await
        .unwrap_err();
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "timeout must kill hung rclone promptly, elapsed={:?}",
        started.elapsed()
    );
    assert!(
        timeout_err.to_string().contains("timed out"),
        "expected timeout error message, got: {timeout_err}"
    );
}

// ---------------------------------------------------------------------------
// 3. Wave-by-wave durable checkpointing, 0-duplicate resume & live progress
// ---------------------------------------------------------------------------

struct FaultyWaveStore {
    inner: Arc<InMemoryObjectStore>,
    kind: RemoteKind,
    fail_on_put_many_call: AtomicUsize, // 0 = disabled; N = fail on Nth put_many call
    put_many_calls: AtomicUsize,
    last_put_many_concurrency: AtomicUsize,
    fail_enabled: AtomicBool,
}

impl FaultyWaveStore {
    fn new(inner: Arc<InMemoryObjectStore>, kind: RemoteKind) -> Self {
        Self {
            inner,
            kind,
            fail_on_put_many_call: AtomicUsize::new(0),
            put_many_calls: AtomicUsize::new(0),
            last_put_many_concurrency: AtomicUsize::new(0),
            fail_enabled: AtomicBool::new(false),
        }
    }

    fn arm_fail_on_put_many(&self, call_num: usize) {
        self.fail_on_put_many_call.store(call_num, Ordering::SeqCst);
        self.fail_enabled.store(true, Ordering::SeqCst);
    }

    fn disarm_fault(&self) {
        self.fail_enabled.store(false, Ordering::SeqCst);
    }
}

#[async_trait::async_trait]
impl ObjectStore for FaultyWaveStore {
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
        let call_idx = self.put_many_calls.fetch_add(1, Ordering::SeqCst) + 1;
        self.last_put_many_concurrency
            .store(concurrency, Ordering::SeqCst);
        if self.fail_enabled.load(Ordering::SeqCst)
            && self.fail_on_put_many_call.load(Ordering::SeqCst) == call_idx
        {
            return Err(StorageError::QuotaOrRateLimit(format!(
                "injected wave {call_idx} rate limit failure"
            )));
        }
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

fn assert_monotonic_progress(events: &[PushProgress], expected_remote: &str) {
    assert!(!events.is_empty(), "expected non-empty progress callbacks");
    assert_eq!(events[0].stage, "preparing");
    assert_eq!(events[0].wave_index, 0);
    assert_eq!(events[0].completed_objects, 0);
    assert_eq!(events[0].completed_bytes, 0);
    assert_eq!(events[0].completed_events, 0);

    let total_objects = events[0].total_objects;
    let total_bytes = events[0].total_bytes;
    let total_events = events[0].total_events;
    let total_waves = events[0].total_waves;
    assert!(total_waves >= 1);

    for pair in events.windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        assert_eq!(b.remote_name, expected_remote);
        assert!(
            matches!(b.stage.as_str(), "preparing" | "uploading" | "committing"),
            "unexpected stage '{}'",
            b.stage
        );
        assert_eq!(b.total_objects, total_objects);
        assert_eq!(b.total_bytes, total_bytes);
        assert_eq!(b.total_events, total_events);
        assert_eq!(b.total_waves, total_waves);
        assert!(
            b.wave_index >= a.wave_index,
            "wave_index regressed: {} -> {}",
            a.wave_index,
            b.wave_index
        );
        assert!(
            b.completed_objects >= a.completed_objects,
            "completed_objects regressed: {} -> {}",
            a.completed_objects,
            b.completed_objects
        );
        assert!(
            b.completed_bytes >= a.completed_bytes,
            "completed_bytes regressed: {} -> {}",
            a.completed_bytes,
            b.completed_bytes
        );
        assert!(
            b.completed_events >= a.completed_events,
            "completed_events regressed: {} -> {}",
            a.completed_events,
            b.completed_events
        );
    }

    let last = events.last().unwrap();
    assert_eq!(last.stage, "committing");
    assert_eq!(last.wave_index, total_waves);
    assert_eq!(last.completed_objects, total_objects);
    assert_eq!(last.completed_bytes, total_bytes);
    assert_eq!(last.completed_events, total_events);
}

#[tokio::test]
async fn mode_a_wave_checkpointing_resumes_after_wave2_failure_with_zero_redundant_puts() {
    let inner = Arc::new(InMemoryObjectStore::new());
    let store = Arc::new(FaultyWaveStore::new(inner.clone(), RemoteKind::Rclone));
    let dlp = DefaultDlpScanner::new();
    let policy = DlpPolicy::default();
    let project = make_project_identity("git-aabbccddeeff0011", "wave-checkpoint-repo");

    let tmp1 = tempfile::tempdir().unwrap();
    let db1 = V2Database::open(tmp1.path().join("index.db")).unwrap();
    let cas1 = LocalCasStore::open(tmp1.path()).unwrap();
    let clock1 = HlcClock::for_device("mac-wave-1");

    // Ingest 3 independent sessions, each with 1 unique pack + 1 unique chunk (= 2 objects/session)
    let mut ingested = Vec::new();
    let mut artifact_payloads = BTreeMap::new();
    for idx in 1..=3usize {
        let payload = format!("unique-wave-{idx}-artifact-content-{}", idx * 997).into_bytes();
        let req = IngestRequest {
            device_id: "mac-wave-1".to_string(),
            harness: HarnessId::Antigravity,
            conversation_id: Some(format!("conv-wave-{idx}")),
            title: format!("Wave Session {idx}"),
            project_identity_override: Some(project.clone()),
            created_at: format!("2026-12-04T01:0{idx}:00Z"),
            updated_at: format!("2026-12-04T01:0{idx}:10Z"),
            turns: vec![make_turn(
                0,
                TurnRole::User,
                format!("wave {idx} turn content"),
                &format!("2026-12-04T01:0{idx}:05Z"),
            )],
            tags: vec![format!("wave-{idx}")],
            artifacts: vec![IngestArtifact {
                relative_path: format!("wave-{idx}.bin"),
                artifact_kind: ArtifactKind::NativeMirror,
                bytes: payload.clone(),
                mime_type: Some("application/octet-stream".to_string()),
            }],
            snapshot_kind: SnapshotKind::HeadLatest,
            ..Default::default()
        };
        let out = ingest_exported_session(&req, &db1, &cas1, &clock1, &dlp, &policy).unwrap();
        artifact_payloads.insert(out.session_id, payload);
        ingested.push(out);
    }

    let pending_before = db1
        .list_pending_outbox_events("origin", false, 1000)
        .unwrap();
    assert!(pending_before.len() >= 9);

    // Inject fault on Wave 2's `put_many` call!
    store.arm_fail_on_put_many(2);

    let progress_run1: Arc<Mutex<Vec<PushProgress>>> = Arc::new(Mutex::new(Vec::new()));
    let progress_run1_cb = progress_run1.clone();

    let catalog1 = Arc::new(ModeACatalog::with_options(
        store.clone(),
        VaultEncryptionConfig::Plaintext,
        ModeACatalogOptions {
            concurrency: 12,
            ..Default::default()
        },
    ));
    let engine1 = ModeASyncEngine::new(catalog1);

    let opts_run1 = PushOptions::new("mac-wave-1")
        .with_max_wave_objects(2)
        .with_progress(Arc::new(move |p| {
            progress_run1_cb.lock().unwrap().push(p);
        }));

    let err = engine1
        .push_pending(&db1, &cas1, "origin", &opts_run1)
        .await
        .unwrap_err();
    assert!(
        matches!(err, StorageError::QuotaOrRateLimit(_)),
        "expected injected wave 2 error, got: {err:?}"
    );

    // Concurrency passed to `put_many` for RemoteKind::Rclone must be conservatively capped to <= 4
    assert_eq!(
        store.last_put_many_concurrency.load(Ordering::SeqCst),
        4,
        "Rclone concurrency must be capped at 4"
    );

    // Verify Wave 1 IS ALREADY durably checkpointed in SQLite!
    let wave1_pack = &ingested[0].pack_hash;
    let wave1_snap = db1
        .get_snapshot(&ingested[0].snapshot_hash)
        .unwrap()
        .unwrap();
    let wave1_chunk = &wave1_snap.artifacts[0].chunk_hashes[0];

    assert!(
        db1.has_remote_object("origin", "pack", wave1_pack.as_str())
            .unwrap(),
        "Wave 1 pack MUST be persisted in db.remote_objects before Wave 2 ran"
    );
    assert!(
        db1.has_remote_object("origin", "chunk", wave1_chunk.as_str())
            .unwrap(),
        "Wave 1 chunk MUST be persisted in db.remote_objects before Wave 2 ran"
    );
    assert!(
        !db1.has_remote_object("origin", "pack", ingested[1].pack_hash.as_str())
            .unwrap(),
        "Wave 2 pack must NOT be marked synced after Wave 2 failed"
    );

    let pending_after_fail = db1
        .list_pending_outbox_events("origin", false, 1000)
        .unwrap();
    assert!(
        pending_after_fail.len() < pending_before.len(),
        "Wave 1 outbox events MUST already be marked uploaded ({} -> {})",
        pending_before.len(),
        pending_after_fail.len()
    );
    assert!(
        !pending_after_fail.is_empty(),
        "Waves 2 & 3 outbox events must remain pending"
    );

    let wave1_pack_key = db1
        .get_remote_object("origin", "pack", wave1_pack.as_str())
        .unwrap()
        .unwrap()
        .packfile_key
        .unwrap_or_else(|| layout::pack_key(wave1_pack));
    let wave1_chunk_key = db1
        .get_remote_object("origin", "chunk", wave1_chunk.as_str())
        .unwrap()
        .unwrap()
        .packfile_key
        .unwrap_or_else(|| layout::chunk_key(wave1_chunk));
    assert_eq!(inner.put_count_for_key(&wave1_pack_key), 1);
    assert_eq!(inner.put_count_for_key(&wave1_chunk_key), 1);

    // Check Run 1 progress emitted preparing -> wave 1 uploading/committing -> wave 2 uploading
    {
        let p1 = progress_run1.lock().unwrap();
        assert_eq!(p1[0].stage, "preparing");
        assert_eq!(p1[0].total_waves, 3);
        assert!(p1.iter().any(|p| p.wave_index == 1 && p.completed_objects == 2));
        assert!(p1.iter().any(|p| p.wave_index == 2 && p.stage == "uploading"));
    }

    // Now clear fault and retry using a BRAND-NEW ModeACatalog/Engine instance (cold in-memory
    // cache!) to prove SQLite `remote_objects` & `outbox_events` alone prevent re-uploading Wave 1.
    store.disarm_fault();
    let progress_run2: Arc<Mutex<Vec<PushProgress>>> = Arc::new(Mutex::new(Vec::new()));
    let progress_run2_cb = progress_run2.clone();

    let catalog2 = Arc::new(ModeACatalog::new(store.clone()));
    let engine2 = ModeASyncEngine::new(catalog2);
    let opts_run2 = PushOptions::new("mac-wave-1")
        .with_max_wave_objects(2)
        .with_progress(Arc::new(move |p| {
            progress_run2_cb.lock().unwrap().push(p);
        }));

    let rep2 = engine2
        .push_pending(&db1, &cas1, "origin", &opts_run2)
        .await
        .unwrap();
    assert_eq!(rep2.packs_uploaded, 2, "only Waves 2 & 3 packs should upload");
    assert_eq!(
        rep2.chunks_uploaded, 2,
        "only Waves 2 & 3 chunks should upload"
    );
    assert!(rep2.wal_cursor.is_some());

    // ZERO duplicate PUTs for Wave 1's pack and chunk!
    assert_eq!(
        inner.put_count_for_key(&wave1_pack_key),
        1,
        "Wave 1 pack MUST NOT be re-uploaded on retry"
    );
    assert_eq!(
        inner.put_count_for_key(&wave1_chunk_key),
        1,
        "Wave 1 chunk MUST NOT be re-uploaded on retry"
    );

    // All outbox events are now uploaded!
    assert!(
        db1.list_pending_outbox_events("origin", false, 1000)
            .unwrap()
            .is_empty()
    );

    // Verify Run 2 progress callbacks are strictly monotonic and finish at 100%!
    {
        let p2 = progress_run2.lock().unwrap();
        assert_eq!(p2[0].total_waves, 2, "remaining retry should have 2 waves");
        assert_eq!(p2[0].total_objects, 4);
        assert_monotonic_progress(&p2, "origin");
    }

    // Verify PC 2 pulls eagerly from remote and converges 100% across all 3 waves!
    let tmp2 = tempfile::tempdir().unwrap();
    let db2 = V2Database::open(tmp2.path().join("index.db")).unwrap();
    let cas2 = LocalCasStore::open(tmp2.path()).unwrap();
    let clock2 = HlcClock::for_device("mac-wave-2");
    let engine_pc2 = ModeASyncEngine::new(Arc::new(ModeACatalog::new(inner.clone())));

    engine_pc2
        .pull_and_apply(&db2, &cas2, &clock2, "origin", HydrationMode::Eager)
        .await
        .unwrap();

    for out in &ingested {
        let hyd = hydrate_head_snapshot(&db2, &cas2, out.session_id, &out.head_id).unwrap();
        assert_eq!(hyd.artifacts[0].bytes, artifact_payloads[&out.session_id]);
    }
}

// ---------------------------------------------------------------------------
// 4. `batch_limit` capping vs default full-drain across waves + concurrency cap
// ---------------------------------------------------------------------------

#[tokio::test]
async fn push_options_batch_limit_and_store_concurrency_cap() {
    let inner = Arc::new(InMemoryObjectStore::new());
    let gdrive_store = Arc::new(FaultyWaveStore::new(inner.clone(), RemoteKind::GDrive));
    let dlp = DefaultDlpScanner::new();
    let policy = DlpPolicy::default();
    let project = make_project_identity("git-1234567890abcdef", "batch-limit-repo");

    let tmp = tempfile::tempdir().unwrap();
    let db = V2Database::open(tmp.path().join("index.db")).unwrap();
    let cas = LocalCasStore::open(tmp.path()).unwrap();
    let clock = HlcClock::for_device("mac-limit-1");

    for idx in 1..=5usize {
        let req = IngestRequest {
            device_id: "mac-limit-1".to_string(),
            harness: HarnessId::Codex,
            conversation_id: Some(format!("conv-limit-{idx}")),
            title: format!("Limit Session {idx}"),
            project_identity_override: Some(project.clone()),
            turns: vec![make_turn(
                0,
                TurnRole::User,
                format!("limit session {idx}"),
                &format!("2026-12-04T02:0{idx}:00Z"),
            )],
            artifacts: vec![IngestArtifact {
                relative_path: format!("f-{idx}.txt"),
                artifact_kind: ArtifactKind::User,
                bytes: format!("blob-{idx}").into_bytes(),
                mime_type: Some("text/plain".to_string()),
            }],
            ..Default::default()
        };
        ingest_exported_session(&req, &db, &cas, &clock, &dlp, &policy).unwrap();
    }

    let total_pending = db.list_pending_outbox_events("origin", false, 1000).unwrap().len();
    assert!(total_pending > 5);

    let catalog = Arc::new(ModeACatalog::with_options(
        gdrive_store.clone(),
        VaultEncryptionConfig::Plaintext,
        ModeACatalogOptions {
            concurrency: 16,
            ..Default::default()
        },
    ));
    let engine = ModeASyncEngine::new(catalog);

    // Explicit `with_batch_limit(5)` caps total events pushed to 5 (across small waves of 2)
    let limited_rep = engine
        .push_pending(
            &db,
            &cas,
            "origin",
            &PushOptions::new("mac-limit-1")
                .with_batch_limit(5)
                .with_max_events_per_wave(2),
        )
        .await
        .unwrap();
    assert_eq!(limited_rep.events_pushed, 5);
    assert_eq!(
        gdrive_store.last_put_many_concurrency.load(Ordering::SeqCst),
        4,
        "GDrive concurrency must be capped at 4"
    );

    let remaining = db.list_pending_outbox_events("origin", false, 1000).unwrap().len();
    assert_eq!(remaining, total_pending - 5);

    // Default `PushOptions::new` (`batch_limit == 0`) drains ALL remaining events across waves!
    let full_rep = engine
        .push_pending(
            &db,
            &cas,
            "origin",
            &PushOptions::new("mac-limit-1").with_max_events_per_wave(2),
        )
        .await
        .unwrap();
    assert_eq!(full_rep.events_pushed, remaining);
    assert!(
        db.list_pending_outbox_events("origin", false, 1000)
            .unwrap()
            .is_empty()
    );

    // Verify non-rate-limited store (S3) preserves full configured concurrency (16)
    let s3_store = Arc::new(FaultyWaveStore::new(
        Arc::new(InMemoryObjectStore::new()),
        RemoteKind::S3,
    ));
    let s3_catalog = ModeACatalog::with_options(
        s3_store.clone(),
        VaultEncryptionConfig::Plaintext,
        ModeACatalogOptions {
            concurrency: 16,
            ..Default::default()
        },
    );
    let dummy_hash = huma_core::hash::hash_chunk(b"s3-concurrency-check");
    s3_catalog
        .push_events_detailed(PushBatch {
            writer_device_id: "mac-s3".to_string(),
            events: Vec::new(),
            packs: Vec::new(),
            chunks: vec![(dummy_hash, b"wire".to_vec())],
        })
        .await
        .unwrap();
    assert_eq!(
        s3_store.last_put_many_concurrency.load(Ordering::SeqCst),
        16,
        "S3 concurrency must NOT be capped at 4"
    );
}

// ---------------------------------------------------------------------------
// 5. Single oversized session (> max_wave_bytes / > max_wave_objects) still succeeds
// ---------------------------------------------------------------------------

#[tokio::test]
async fn single_session_exceeding_wave_byte_cap_still_uploads_in_single_wave() {
    let inner = Arc::new(InMemoryObjectStore::new());
    let dlp = DefaultDlpScanner::new();
    let policy = DlpPolicy::default();
    let project = make_project_identity("git-fedcba9876543210", "oversized-wave-repo");

    let tmp = tempfile::tempdir().unwrap();
    let db = V2Database::open(tmp.path().join("index.db")).unwrap();
    let cas = LocalCasStore::open(tmp.path()).unwrap();
    let clock = HlcClock::for_device("mac-big-1");

    // Create a ~100 KiB incompressible payload while configuring `max_wave_bytes = 1024` (1 KiB).
    let mut big_payload = vec![0u8; 100 * 1024];
    let mut state = 0x55aa_1234_9876_fedcu64;
    for chunk in big_payload.chunks_mut(8) {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let bytes = state.to_le_bytes();
        let n = chunk.len();
        chunk.copy_from_slice(&bytes[..n]);
    }

    let req = IngestRequest {
        device_id: "mac-big-1".to_string(),
        harness: HarnessId::Antigravity,
        conversation_id: Some("conv-oversized".to_string()),
        title: "Oversized Session".to_string(),
        project_identity_override: Some(project),
        turns: vec![make_turn(
            0,
            TurnRole::User,
            "oversized artifact turn",
            "2026-12-04T03:00:00Z",
        )],
        artifacts: vec![IngestArtifact {
            relative_path: "big.bin".to_string(),
            artifact_kind: ArtifactKind::NativeMirror,
            bytes: big_payload,
            mime_type: Some("application/octet-stream".to_string()),
        }],
        ..Default::default()
    };
    ingest_exported_session(&req, &db, &cas, &clock, &dlp, &policy).unwrap();

    let progress: Arc<Mutex<Vec<PushProgress>>> = Arc::new(Mutex::new(Vec::new()));
    let progress_cb = progress.clone();
    let engine = ModeASyncEngine::new(Arc::new(ModeACatalog::new(inner.clone())));

    let rep = engine
        .push_pending(
            &db,
            &cas,
            "origin",
            &PushOptions::new("mac-big-1")
                .with_max_wave_bytes(1024)
                .with_max_wave_objects(1)
                .with_progress(Arc::new(move |p| {
                    progress_cb.lock().unwrap().push(p);
                })),
        )
        .await
        .unwrap();

    assert!(rep.events_pushed >= 3);
    assert_eq!(rep.packs_uploaded, 1);
    assert!(rep.chunks_uploaded >= 1);
    assert!(
        db.list_pending_outbox_events("origin", false, 100)
            .unwrap()
            .is_empty()
    );

    let captured = progress.lock().unwrap();
    assert_eq!(captured[0].total_waves, 1);
    assert_monotonic_progress(&captured, "origin");
}

// ---------------------------------------------------------------------------
// 6. Missing local `.hpack` self-heal during ModeASyncEngine::push_pending
// ---------------------------------------------------------------------------

#[tokio::test]
async fn push_pending_self_heals_missing_local_pack_from_sqlite_and_syncs_losslessly_to_second_device() {
    let remote = Arc::new(InMemoryObjectStore::new());
    let dlp = DefaultDlpScanner::new();
    let policy = DlpPolicy::default();
    let project = make_project_identity("git-a1b2c3d4e5f60718", "self-heal-repo");

    // Device 1: ingest a session containing both a normal turn and a large >= 4 KiB code turn
    // (which produces a disaggregated TurnBlob `.hchk`).
    let tmp1 = tempfile::tempdir().unwrap();
    let db1 = V2Database::open(tmp1.path().join("index.db")).unwrap();
    let cas1 = LocalCasStore::open(tmp1.path()).unwrap();
    let clock1 = HlcClock::for_device("mac-heal-1");

    let large_block: String = (0..200)
        .map(|i| format!("let entry_{i:03}: usize = {i} * 2 + 1;\n"))
        .collect();
    let big_turn_content = format!("Code snapshot:\n```rust\n{large_block}```\nEnd.");
    assert!(big_turn_content.len() > huma_core::TURN_BLOB_THRESHOLD_BYTES);

    let req = IngestRequest {
        device_id: "mac-heal-1".to_string(),
        harness: HarnessId::ClaudeCode,
        conversation_id: Some("conv-missing-pack".to_string()),
        title: "Self-Healed Session".to_string(),
        project_identity_override: Some(project),
        created_at: "2026-12-04T04:00:00Z".to_string(),
        updated_at: "2026-12-04T04:01:00Z".to_string(),
        turns: vec![
            make_turn(0, TurnRole::User, "Please write the table.", "2026-12-04T04:00:00Z"),
            make_turn(1, TurnRole::Assistant, big_turn_content.clone(), "2026-12-04T04:01:00Z"),
        ],
        snapshot_kind: SnapshotKind::HeadLatest,
        ..Default::default()
    };
    let out = ingest_exported_session(&req, &db1, &cas1, &clock1, &dlp, &policy).unwrap();

    // Delete the pending session's `.hpack` file on disk before push_pending (reproducing the
    // v2.1.1 TOCTOU race that wedged Wave 1 with StorageError::NotFound).
    let pack_path = cas1.pack_path(out.pack_hash.as_str()).unwrap();
    assert!(pack_path.is_file());
    std::fs::remove_file(&pack_path).unwrap();
    assert!(!pack_path.exists());

    // Push from Device 1: MUST self-heal from SQLite and succeed with 0 errors!
    let engine1 = ModeASyncEngine::new(Arc::new(ModeACatalog::new(remote.clone())));
    let push_rep = engine1
        .push_pending(&db1, &cas1, "origin", &PushOptions::new("mac-heal-1"))
        .await
        .expect("push_pending must self-heal missing local .hpack from SQLite");
    assert!(push_rep.events_pushed >= 3);
    assert_eq!(push_rep.packs_uploaded, 1);
    assert!(
        db1.list_pending_outbox_events("origin", false, 100)
            .unwrap()
            .is_empty(),
        "all pending outbox events must drain cleanly after self-heal"
    );

    // Device 2: pull from remote and verify 100% of turns (including full rehydrated large block!)
    let tmp2 = tempfile::tempdir().unwrap();
    let db2 = V2Database::open(tmp2.path().join("index.db")).unwrap();
    let cas2 = LocalCasStore::open(tmp2.path()).unwrap();
    let clock2 = HlcClock::for_device("mac-heal-2");
    let engine2 = ModeASyncEngine::new(Arc::new(ModeACatalog::new(remote.clone())));

    let pull_rep = engine2
        .pull_and_apply(&db2, &cas2, &clock2, "origin", HydrationMode::OnDemand)
        .await
        .expect("device 2 pull_and_apply must succeed");
    assert_eq!(pull_rep.turns_indexed, 2);

    let hydrated = hydrate_head_snapshot(&db2, &cas2, out.session_id, &out.head_id).unwrap();
    assert_eq!(hydrated.turns.len(), 2);
    assert_eq!(hydrated.turns[0].content, "Please write the table.");
    assert_eq!(hydrated.turns[1].content, big_turn_content);
}
