//! Integration tests for batch `ObjectStore::get_many`, `RcloneObjectStore::get_many`, and
//! Mode A batch WAL + Packfile cold pulling (`catalog.rs` + `engine.rs`).

use huma_core::cas::LocalCasStore;
use huma_core::db::{SessionListFilter, V2Database};
use huma_core::dlp::DefaultDlpScanner;
use huma_core::fingerprint::ProjectIdentity;
use huma_core::hlc::HlcClock;
use huma_core::ids::{HarnessId, ProjectId};
use huma_core::ingest::{
    ingest_exported_session, IngestArtifact, IngestRequest, IngestTurn,
};
#[cfg(unix)]
use huma_core::ingest::hydrate_head_snapshot;
use huma_core::model::{
    ArtifactKind, ProjectKind, SnapshotKind, TurnRole, TurnStatus, TurnType,
};
use huma_core::traits::DlpPolicy;
use huma_storage::{
    HydrationMode, InMemoryObjectStore, LocalObjectStore, ModeACatalog, ModeACatalogOptions,
    ModeASyncEngine, ObjectMeta, ObjectPayload, ObjectStore, ProviderStorageQuota, PushOptions,
    PutOptions, PutReceipt, RemoteKind, StorageError, StorageResult, SyncCursorSet,
    VaultEncryptionConfig, VerifyReport,
};
#[cfg(unix)]
use huma_storage::{RcloneConfig, RcloneObjectStore};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

fn make_project(id: &str, name: &str) -> ProjectIdentity {
    ProjectIdentity {
        project_id: ProjectId::new(id).unwrap(),
        name: name.to_string(),
        kind: ProjectKind::Git,
        root_path: None,
        git_root_commit: Some("4444444444444444444444444444444444444444".to_string()),
        git_remote_url: Some(format!("github.com/huma-batch-pull/{name}")),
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
struct RecordedGetMany {
    keys: Vec<String>,
    concurrency: usize,
}

struct BatchPullProbeStore {
    inner: Arc<InMemoryObjectStore>,
    kind: RemoteKind,
    get_many_calls: Mutex<Vec<RecordedGetMany>>,
    single_get_keys: Mutex<Vec<String>>,
    force_missing_key: Mutex<Option<String>>,
}

impl BatchPullProbeStore {
    fn new(kind: RemoteKind) -> Self {
        Self {
            inner: Arc::new(InMemoryObjectStore::new()),
            kind,
            get_many_calls: Mutex::new(Vec::new()),
            single_get_keys: Mutex::new(Vec::new()),
            force_missing_key: Mutex::new(None),
        }
    }

    fn reset_logs(&self) {
        self.get_many_calls.lock().unwrap().clear();
        self.single_get_keys.lock().unwrap().clear();
    }

    fn recorded_get_many(&self) -> Vec<RecordedGetMany> {
        self.get_many_calls.lock().unwrap().clone()
    }

    fn recorded_single_gets(&self) -> Vec<String> {
        self.single_get_keys.lock().unwrap().clone()
    }

    fn set_force_missing(&self, key: Option<String>) {
        *self.force_missing_key.lock().unwrap() = key;
    }
}

#[async_trait::async_trait]
impl ObjectStore for BatchPullProbeStore {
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
        self.single_get_keys.lock().unwrap().push(key.to_string());
        if self.force_missing_key.lock().unwrap().as_deref() == Some(key) {
            return Ok(None);
        }
        self.inner.get(key).await
    }

    async fn get_many(
        &self,
        keys: &[String],
        concurrency: usize,
    ) -> StorageResult<HashMap<String, Option<ObjectPayload>>> {
        self.get_many_calls.lock().unwrap().push(RecordedGetMany {
            keys: keys.to_vec(),
            concurrency,
        });
        let missing_override = self.force_missing_key.lock().unwrap().clone();
        let mut res = self.inner.get_many(keys, concurrency).await?;
        if let Some(ref missing_key) = missing_override {
            if let Some(slot) = res.get_mut(missing_key) {
                *slot = None;
            }
        }
        Ok(res)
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

// ---------------------------------------------------------------------------
// 1. Default ObjectStore::get_many on InMemory + Local stores
// ---------------------------------------------------------------------------

#[tokio::test]
async fn default_object_store_get_many_works_on_memory_and_local_stores() {
    let mem = InMemoryObjectStore::new();
    mem.put("v2/a.bin", b"alpha".to_vec(), PutOptions::default())
        .await
        .unwrap();
    mem.put("v2/b.bin", b"beta".to_vec(), PutOptions::default())
        .await
        .unwrap();
    mem.reset_metrics();

    assert!(mem.get_many(&[], 4).await.unwrap().is_empty());
    assert_eq!(mem.metrics().gets, 0);

    let keys = vec![
        "v2/a.bin".to_string(),
        "v2/b.bin".to_string(),
        "v2/a.bin".to_string(), // duplicate must only trigger 1 `get`
        "v2/missing.bin".to_string(),
    ];
    let got = mem.get_many(&keys, 4).await.unwrap();
    assert_eq!(got.len(), 3);
    assert_eq!(got["v2/a.bin"].as_ref().unwrap().bytes, b"alpha");
    assert_eq!(got["v2/b.bin"].as_ref().unwrap().bytes, b"beta");
    assert!(got["v2/missing.bin"].is_none());
    assert_eq!(
        mem.metrics().gets,
        3,
        "default get_many must deduplicate keys before issuing self.get calls"
    );

    let local_dir = tempfile::tempdir().unwrap();
    let local = LocalObjectStore::new(local_dir.path());
    local
        .put("v2/x/1.hwal", b"wal-1".to_vec(), PutOptions::default())
        .await
        .unwrap();
    local
        .put("v2/x/2.hwal", b"wal-2".to_vec(), PutOptions::default())
        .await
        .unwrap();
    let local_got = local
        .get_many(
            &[
                "v2/x/1.hwal".to_string(),
                "v2/x/2.hwal".to_string(),
                "v2/x/3.hwal".to_string(),
            ],
            0, // zero concurrency clamps safely to >= 1
        )
        .await
        .unwrap();
    assert_eq!(local_got["v2/x/1.hwal"].as_ref().unwrap().bytes, b"wal-1");
    assert_eq!(local_got["v2/x/2.hwal"].as_ref().unwrap().bytes, b"wal-2");
    assert!(local_got["v2/x/3.hwal"].is_none());
}

// ---------------------------------------------------------------------------
// 2. Mode A batch WAL + Text/Mirror packfile pull, concurrency cap & error semantics
// ---------------------------------------------------------------------------

#[tokio::test]
async fn mode_a_pull_batches_wals_and_packfiles_and_caps_gdrive_rclone_concurrency() {
    let probe = Arc::new(BatchPullProbeStore::new(RemoteKind::GDrive));
    let dlp = DefaultDlpScanner::new();
    let policy = DlpPolicy::default();
    let project = make_project("git-4000000000000001", "batch-pull-probe");

    // Push 10 separate waves across 2 writers (so 10 `.hwal` segments + 10 Text `.hpak` + Mirror `.hpak`s).
    for (writer_idx, writer_id) in ["writer-alpha", "writer-beta"].iter().enumerate() {
        let tmp = tempfile::tempdir().unwrap();
        let db = V2Database::open(tmp.path().join("index.db")).unwrap();
        let cas = LocalCasStore::open(tmp.path()).unwrap();
        let clock = HlcClock::for_device(writer_id);
        let catalog = Arc::new(ModeACatalog::with_options(
            probe.clone(),
            VaultEncryptionConfig::Plaintext,
            ModeACatalogOptions {
                concurrency: 12,
                ..ModeACatalogOptions::default()
            },
        ));
        let engine = ModeASyncEngine::new(catalog);

        for i in 0..5usize {
            let blob_body: String = (0..120)
                .map(|ln| format!("fn {writer_id}_s{i}_l{ln}() -> u32 {{ {} }}\n", ln + i))
                .collect();
            assert!(blob_body.len() > 4096);

            let req = IngestRequest {
                device_id: (*writer_id).to_string(),
                harness: HarnessId::ClaudeCode,
                conversation_id: Some(format!("conv-{writer_idx}-{i}")),
                title: format!("Batch Pull Session {writer_id} #{i}"),
                project_identity_override: Some(project.clone()),
                created_at: format!("2026-12-05T01:{:02}:{:02}Z", writer_idx, i),
                updated_at: format!("2026-12-05T01:{:02}:{:02}Z", writer_idx, i),
                turns: vec![make_turn(
                    0,
                    TurnRole::Assistant,
                    format!("Sentinel_{writer_id}_{i}:\n```rust\n{blob_body}```"),
                    &format!("2026-12-05T01:{:02}:{:02}Z", writer_idx, i),
                )],
                artifacts: vec![
                    IngestArtifact {
                        artifact_kind: ArtifactKind::NativeMirror,
                        relative_path: format!("mirror-{writer_idx}-{i}-a.bin"),
                        mime_type: Some("application/octet-stream".to_string()),
                        bytes: vec![(writer_idx * 17 + i) as u8; 1024],
                    },
                    IngestArtifact {
                        artifact_kind: ArtifactKind::NativeMirror,
                        relative_path: format!("mirror-{writer_idx}-{i}-b.bin"),
                        mime_type: Some("application/octet-stream".to_string()),
                        bytes: vec![(writer_idx * 31 + i + 100) as u8; 1024],
                    },
                ],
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

    // Cold pull on a fresh device (HydrationMode::OnDemand) with configured concurrency = 12.
    probe.reset_logs();
    let cold_tmp = tempfile::tempdir().unwrap();
    let cold_db = V2Database::open(cold_tmp.path().join("index.db")).unwrap();
    let cold_cas = LocalCasStore::open(cold_tmp.path()).unwrap();
    let cold_clock = HlcClock::for_device("cold-reader-gdrive");
    let cold_catalog = Arc::new(ModeACatalog::with_options(
        probe.clone(),
        VaultEncryptionConfig::Plaintext,
        ModeACatalogOptions {
            concurrency: 12,
            ..ModeACatalogOptions::default()
        },
    ));
    let cold_engine = ModeASyncEngine::new(cold_catalog.clone());

    let rep = cold_engine
        .pull_and_apply(
            &cold_db,
            &cold_cas,
            &cold_clock,
            "origin",
            HydrationMode::OnDemand,
        )
        .await
        .unwrap();
    assert_eq!(rep.packs_downloaded, 10);
    assert_eq!(rep.chunks_downloaded, 10); // 10 disaggregated TurnBlobs, 0 Mirror chunks
    assert_eq!(rep.heads_advanced, 10);

    // Every single `get_many` call MUST have capped concurrency <= 4 for RemoteKind::GDrive!
    let batch_calls = probe.recorded_get_many();
    assert_eq!(
        batch_calls.len(),
        2,
        "expected exactly 2 batch get_many calls (1 for 10 WALs + 1 for 10 Text packfiles), got: {batch_calls:?}"
    );
    assert_eq!(batch_calls[0].keys.len(), 10);
    assert!(batch_calls[0].keys.iter().all(|k| k.ends_with(".hwal")));
    assert_eq!(batch_calls[0].concurrency, 4);
    assert_eq!(batch_calls[1].keys.len(), 10);
    assert!(batch_calls[1].keys.iter().all(|k| k.ends_with(".hpak")));
    assert_eq!(batch_calls[1].concurrency, 4);

    // Only `v2/vault.json` should have used a single `get` (ZERO single-key WAL or packfile GETs!).
    assert_eq!(probe.recorded_single_gets(), vec!["v2/vault.json"]);

    // Verify FTS5 & TurnBlob rehydration succeeded across all 10 sessions.
    let hits = cold_db
        .search_sessions_and_turns("Sentinel_writer-beta_4", 10)
        .unwrap();
    assert!(!hits.turns.is_empty());

    // Missing WAL inside batch `get_many` must return StorageError::NotFound cleanly without mutating cursors.
    let first_wal = batch_calls[0].keys[0].clone();
    probe.set_force_missing(Some(first_wal.clone()));
    let err = cold_catalog
        .pull_events_detailed(&SyncCursorSet::default())
        .await
        .unwrap_err();
    assert!(
        matches!(err, StorageError::NotFound { ref key } if key == &first_wal),
        "missing WAL in get_many batch must surface StorageError::NotFound, got {err:?}"
    );
    probe.set_force_missing(None);

    // Verify S3 keeps full configured concurrency (no artificial <= 4 cap).
    let s3_probe = Arc::new(BatchPullProbeStore::new(RemoteKind::S3));
    for key in probe.inner.all_keys() {
        let payload = probe.inner.get(&key).await.unwrap().unwrap();
        s3_probe
            .put(&key, payload.bytes, PutOptions::default())
            .await
            .unwrap();
    }
    s3_probe.reset_logs();
    let s3_catalog = Arc::new(ModeACatalog::with_options(
        s3_probe.clone(),
        VaultEncryptionConfig::Plaintext,
        ModeACatalogOptions {
            concurrency: 8,
            ..ModeACatalogOptions::default()
        },
    ));
    let s3_pulled = s3_catalog
        .pull_events_detailed(&SyncCursorSet::default())
        .await
        .unwrap();
    assert!(!s3_pulled.events.is_empty());
    let s3_calls = s3_probe.recorded_get_many();
    assert_eq!(s3_calls.len(), 1);
    assert_eq!(s3_calls[0].keys.len(), 10);
    assert_eq!(s3_calls[0].concurrency, 8);
}

// ---------------------------------------------------------------------------
// 3. Wave-bounded Text packfile pull (>64 packfiles -> 2 waves instead of 70 GETs)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn mode_a_cold_pull_partitions_many_text_packfiles_into_bounded_waves() {
    let probe = Arc::new(BatchPullProbeStore::new(RemoteKind::Rclone));
    let dlp = DefaultDlpScanner::new();
    let policy = DlpPolicy::default();
    let project = make_project("git-4000000000000002", "wave-bounded-pull");

    let src_tmp = tempfile::tempdir().unwrap();
    let src_db = V2Database::open(src_tmp.path().join("index.db")).unwrap();
    let src_cas = LocalCasStore::open(src_tmp.path()).unwrap();
    let src_clock = HlcClock::for_device("dev-many-waves");
    let src_catalog = Arc::new(ModeACatalog::new(probe.clone()));
    let src_engine = ModeASyncEngine::new(src_catalog);

    // Push 70 separate small waves -> 70 `.hwal` files + 70 Text `.hpak` packfiles.
    for i in 0..70usize {
        let req = IngestRequest {
            device_id: "dev-many-waves".to_string(),
            harness: HarnessId::Codex,
            conversation_id: Some(format!("conv-wave-{i:03}")),
            title: format!("Wave Session #{i:03}"),
            project_identity_override: Some(project.clone()),
            created_at: format!("2026-12-05T02:{:02}:{:02}Z", i / 60, i % 60),
            updated_at: format!("2026-12-05T02:{:02}:{:02}Z", i / 60, i % 60),
            turns: vec![make_turn(
                0,
                TurnRole::User,
                format!("Unique wave prompt #{i:03}"),
                &format!("2026-12-05T02:{:02}:{:02}Z", i / 60, i % 60),
            )],
            snapshot_kind: SnapshotKind::HeadLatest,
            ..Default::default()
        };
        ingest_exported_session(&req, &src_db, &src_cas, &src_clock, &dlp, &policy).unwrap();
        src_engine
            .push_pending(&src_db, &src_cas, "origin", &PushOptions::new("dev-many-waves"))
            .await
            .unwrap();
    }

    probe.reset_logs();
    let dst_tmp = tempfile::tempdir().unwrap();
    let dst_db = V2Database::open(dst_tmp.path().join("index.db")).unwrap();
    let dst_cas = LocalCasStore::open(dst_tmp.path()).unwrap();
    let dst_clock = HlcClock::for_device("dev-cold-waves");
    let dst_catalog = Arc::new(ModeACatalog::with_options(
        probe.clone(),
        VaultEncryptionConfig::Plaintext,
        ModeACatalogOptions {
            concurrency: 8,
            ..ModeACatalogOptions::default()
        },
    ));
    let dst_engine = ModeASyncEngine::new(dst_catalog);

    let rep = dst_engine
        .pull_and_apply(
            &dst_db,
            &dst_cas,
            &dst_clock,
            "origin",
            HydrationMode::OnDemand,
        )
        .await
        .unwrap();
    assert_eq!(rep.packs_downloaded, 70);
    assert_eq!(rep.heads_advanced, 70);
    assert_eq!(
        dst_db
            .list_sessions(&SessionListFilter {
                limit: 200,
                ..Default::default()
            })
            .unwrap()
            .len(),
        70
    );

    // 1 batch get_many for 70 WALs + 3 bounded waves (32 + 32 + 6) for 70 Text packfiles!
    let calls = probe.recorded_get_many();
    assert_eq!(
        calls.len(),
        4,
        "expected 1 WAL batch + 3 packfile waves (32+32+6), got {calls:?}"
    );
    assert_eq!(calls[0].keys.len(), 70);
    assert_eq!(calls[0].concurrency, 4);
    assert_eq!(calls[1].keys.len(), 32);
    assert_eq!(calls[1].concurrency, 4);
    assert_eq!(calls[2].keys.len(), 32);
    assert_eq!(calls[2].concurrency, 4);
    assert_eq!(calls[3].keys.len(), 6);
    assert_eq!(calls[3].concurrency, 4);
}

// ---------------------------------------------------------------------------
// 4. End-to-end Mode A cold pull over RcloneObjectStore (single-process `rclone copy --files-from-raw`)
// ---------------------------------------------------------------------------

#[cfg(unix)]
fn write_fake_executable(path: &std::path::Path, content: &str) {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;

    let mut tmp_os = path.as_os_str().to_os_string();
    tmp_os.push(".tmp");
    let tmp_path = std::path::PathBuf::from(tmp_os);
    {
        let mut file = std::fs::File::create(&tmp_path).unwrap();
        file.write_all(content.as_bytes()).unwrap();
        file.sync_all().unwrap();
    }
    let mut perms = std::fs::metadata(&tmp_path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&tmp_path, perms).unwrap();
    std::fs::rename(&tmp_path, path).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn mode_a_cold_pull_over_rclone_fetches_many_wals_and_packfiles_via_batch_copy_not_cat() {
    let dir = tempfile::tempdir().unwrap();
    let remote_root = dir.path().join("fake-gdrive-root");
    std::fs::create_dir_all(&remote_root).unwrap();
    let fake_bin = dir.path().join("fake-rclone-e2e");
    let invocations_log = dir.path().join("e2e_invocations.log");

    // Full local-dir-backed fake `rclone` supporting `rcat`, `cat`, `copy` (both upload &
    // `--files-from-raw` download), `lsjson --recursive`, `lsjson --stat`, `deletefile`.
    let script = format!(
        r#"#!/bin/sh
set -eu
printf '%s\n' "$*" >> '{invocations}'
subcmd="$1"
shift
REMOTE_PREFIX="huma-gdrive:HumaSync"
ROOT="{remote}"

case "$subcmd" in
  rcat)
    while [ "$#" -gt 0 ] && [ "$1" != "--" ]; do shift; done
    shift
    target="$1"
    rel="${{target#$REMOTE_PREFIX/}}"
    dst="$ROOT/$rel"
    mkdir -p "$(dirname "$dst")"
    cat > "$dst"
    exit 0
    ;;
  cat)
    offset=""
    count=""
    while [ "$#" -gt 0 ] && [ "$1" != "--" ]; do
      if [ "$1" = "--offset" ]; then shift; offset="$1"; fi
      if [ "$1" = "--count" ]; then shift; count="$1"; fi
      shift
    done
    shift
    target="$1"
    rel="${{target#$REMOTE_PREFIX/}}"
    src="$ROOT/$rel"
    if [ ! -f "$src" ]; then
      echo "ERROR : object not found" >&2
      exit 3
    fi
    if [ -n "$offset" ] && [ -n "$count" ]; then
      dd if="$src" bs=1 skip="$offset" count="$count" 2>/dev/null
    else
      cat "$src"
    fi
    exit 0
    ;;
  copy)
    list_file=""
    while [ "$#" -gt 0 ] && [ "$1" != "--" ]; do
      if [ "$1" = "--files-from-raw" ]; then
        shift
        list_file="$1"
      fi
      shift
    done
    shift # consume '--'
    src="$1"
    dst="$2"
    if [ -n "$list_file" ]; then
      # Download: remote -> local staging dir
      while IFS= read -r rel; do
        [ -z "$rel" ] && continue
        sfile="$ROOT/$rel"
        if [ -f "$sfile" ]; then
          dfile="$dst/$rel"
          mkdir -p "$(dirname "$dfile")"
          cp "$sfile" "$dfile"
        fi
      done < "$list_file"
    else
      # Upload: local staging dir -> remote
      (
        cd "$src"
        find . -type f | while IFS= read -r rel; do
          clean="${{rel#./}}"
          dfile="$ROOT/$clean"
          mkdir -p "$(dirname "$dfile")"
          cp "$rel" "$dfile"
        done
      )
    fi
    exit 0
    ;;
  lsjson)
    is_stat=0
    while [ "$#" -gt 0 ] && [ "$1" != "--" ]; do
      if [ "$1" = "--stat" ]; then is_stat=1; fi
      shift
    done
    shift
    target="$1"
    if [ "$target" = "$REMOTE_PREFIX" ]; then
      sub="$ROOT"
    else
      rel="${{target#$REMOTE_PREFIX/}}"
      sub="$ROOT/$rel"
    fi
    if [ "$is_stat" -eq 1 ]; then
      if [ -f "$sub" ]; then
        printf '{{}}'
        exit 0
      fi
      echo "ERROR : object not found" >&2
      exit 3
    fi
    if [ ! -d "$sub" ]; then
      echo "ERROR : directory not found" >&2
      exit 3
    fi
    printf '['
    (
      cd "$sub"
      first=1
      find . -type f | sort | while IFS= read -r rel; do
        clean="${{rel#./}}"
        sz="$(wc -c < "$rel" | tr -d '[:space:]')"
        if [ "$first" -eq 0 ]; then printf ','; fi
        first=0
        printf '{{"Path":"%s","Size":%s,"ModTime":"2026-12-05T04:00:00Z","IsDir":false}}' "$clean" "$sz"
      done
    )
    printf ']'
    exit 0
    ;;
  deletefile)
    while [ "$#" -gt 0 ] && [ "$1" != "--" ]; do shift; done
    shift
    target="$1"
    rel="${{target#$REMOTE_PREFIX/}}"
    rm -f "$ROOT/$rel"
    exit 0
    ;;
  *)
    exit 1
    ;;
esac
"#,
        invocations = invocations_log.display(),
        remote = remote_root.display(),
    );
    write_fake_executable(&fake_bin, &script);

    let store: Arc<dyn ObjectStore> = Arc::new(
        RcloneObjectStore::new(RcloneConfig {
            remote_name: "huma-gdrive".to_string(),
            remote_path: "HumaSync".to_string(),
            rclone_bin: Some(fake_bin.to_string_lossy().into_owned()),
        })
        .unwrap(),
    );

    let dlp = DefaultDlpScanner::new();
    let policy = DlpPolicy::default();
    let project = make_project("git-4000000000000003", "rclone-cold-pull-e2e");

    // Device A pushes 15 separate waves (producing 15 `.hwal` segments + 15 Text `.hpak` + 15 Mirror `.hpak`s).
    let dev_a_tmp = tempfile::tempdir().unwrap();
    let dev_a_db = V2Database::open(dev_a_tmp.path().join("index.db")).unwrap();
    let dev_a_cas = LocalCasStore::open(dev_a_tmp.path()).unwrap();
    let dev_a_clock = HlcClock::for_device("yskj0849-9927");
    let dev_a_engine = ModeASyncEngine::new(Arc::new(ModeACatalog::new(store.clone())));

    let mut expected_mirror_bytes: Vec<(huma_core::ids::SessionId, huma_core::ids::HeadId, Vec<u8>)> =
        Vec::new();

    for i in 0..15usize {
        let code_blob: String = (0..120)
            .map(|ln| format!("pub fn rclone_batch_pull_{i:02}_{ln:02}() -> usize {{ {} }}\n", i * 100 + ln))
            .collect();
        assert!(code_blob.len() > 4096);
        let mirror_a = vec![(i as u8) + 1; 2048];
        let mirror_b = vec![(i as u8) + 101; 2048];

        let req = IngestRequest {
            device_id: "yskj0849-9927".to_string(),
            harness: HarnessId::ClaudeCode,
            conversation_id: Some(format!("rclone-conv-{i:02}")),
            title: format!("Rclone Cold Pull Session #{i:02}"),
            project_identity_override: Some(project.clone()),
            created_at: format!("2026-12-05T03:{:02}:00Z", i),
            updated_at: format!("2026-12-05T03:{:02}:00Z", i),
            turns: vec![make_turn(
                0,
                TurnRole::Assistant,
                format!("RCLONE_BATCH_SENTINEL_{i:02}\n```rust\n{code_blob}```"),
                &format!("2026-12-05T03:{:02}:00Z", i),
            )],
            artifacts: vec![
                IngestArtifact {
                    artifact_kind: ArtifactKind::NativeMirror,
                    relative_path: format!("session-{i:02}-part1.bin"),
                    mime_type: Some("application/octet-stream".to_string()),
                    bytes: mirror_a.clone(),
                },
                IngestArtifact {
                    artifact_kind: ArtifactKind::NativeMirror,
                    relative_path: format!("session-{i:02}-part2.bin"),
                    mime_type: Some("application/octet-stream".to_string()),
                    bytes: mirror_b,
                },
            ],
            snapshot_kind: SnapshotKind::HeadLatest,
            ..Default::default()
        };
        let outcome =
            ingest_exported_session(&req, &dev_a_db, &dev_a_cas, &dev_a_clock, &dlp, &policy)
                .unwrap();
        expected_mirror_bytes.push((outcome.session_id, outcome.head_id, mirror_a));

        dev_a_engine
            .push_pending(&dev_a_db, &dev_a_cas, "origin", &PushOptions::new("yskj0849-9927"))
            .await
            .unwrap();
    }

    // Clear invocation log before cold pull on Device B (OnDemand mode).
    std::fs::write(&invocations_log, "").unwrap();

    let dev_b_tmp = tempfile::tempdir().unwrap();
    let dev_b_db = V2Database::open(dev_b_tmp.path().join("index.db")).unwrap();
    let dev_b_cas = LocalCasStore::open(dev_b_tmp.path()).unwrap();
    let dev_b_clock = HlcClock::for_device("macbook-cold-b");
    let dev_b_engine = ModeASyncEngine::new(Arc::new(ModeACatalog::new(store.clone())));

    let pull_b = dev_b_engine
        .pull_and_apply(
            &dev_b_db,
            &dev_b_cas,
            &dev_b_clock,
            "origin",
            HydrationMode::OnDemand,
        )
        .await
        .unwrap();
    assert_eq!(pull_b.packs_downloaded, 15);
    assert_eq!(pull_b.chunks_downloaded, 15); // 15 TurnBlobs, 0 Mirror chunks
    assert_eq!(pull_b.heads_advanced, 15);
    assert_eq!(
        dev_b_db
            .list_sessions(&SessionListFilter {
                limit: 50,
                ..Default::default()
            })
            .unwrap()
            .len(),
        15
    );

    // Every disaggregated TurnBlob across all 15 sessions must be rehydrated & FTS5 searchable.
    for i in [0usize, 7, 14] {
        let hits = dev_b_db
            .search_sessions_and_turns(&format!("RCLONE_BATCH_SENTINEL_{i:02}"), 5)
            .unwrap();
        assert!(!hits.turns.is_empty(), "missing FTS hit for session #{i:02}");
    }

    let inv_b: Vec<String> = std::fs::read_to_string(&invocations_log)
        .unwrap()
        .lines()
        .map(ToString::to_string)
        .collect();
    let copy_get_b: Vec<&String> = inv_b
        .iter()
        .filter(|l| l.starts_with("copy --files-from-raw "))
        .collect();
    let cat_b: Vec<&String> = inv_b.iter().filter(|l| l.starts_with("cat ")).collect();

    assert_eq!(
        copy_get_b.len(),
        2,
        "OnDemand cold pull of 15 WALs + 15 Text packfiles MUST issue exactly 2 batch `rclone copy --files-from-raw` calls (1 WAL batch + 1 Text packfile batch), got: {inv_b:?}"
    );
    assert_eq!(
        cat_b.len(),
        1,
        "only `v2/vault.json` should use `rclone cat` (ZERO per-WAL / per-packfile `rclone cat` calls!), got: {cat_b:?}"
    );
    assert!(cat_b[0].ends_with("huma-gdrive:HumaSync/v2/vault.json"));

    // Clear invocation log and run Eager cold pull on Device C -> batch-pulls WALs, Text `.hpak`s, AND Mirror `.hpak`s!
    std::fs::write(&invocations_log, "").unwrap();
    let dev_c_tmp = tempfile::tempdir().unwrap();
    let dev_c_db = V2Database::open(dev_c_tmp.path().join("index.db")).unwrap();
    let dev_c_cas = LocalCasStore::open(dev_c_tmp.path()).unwrap();
    let dev_c_clock = HlcClock::for_device("macbook-cold-c");
    let dev_c_engine = ModeASyncEngine::new(Arc::new(ModeACatalog::new(store)));

    let pull_c = dev_c_engine
        .pull_and_apply(
            &dev_c_db,
            &dev_c_cas,
            &dev_c_clock,
            "origin",
            HydrationMode::Eager,
        )
        .await
        .unwrap();
    assert_eq!(pull_c.packs_downloaded, 15);
    assert_eq!(pull_c.chunks_downloaded, 45); // 15 TurnBlobs + 30 Mirror chunks
    assert_eq!(pull_c.heads_advanced, 15);

    // Verify Mirror artifact bytes hydrated cleanly from batched Mirror packfiles!
    let (sid0, hid0, expected0) = &expected_mirror_bytes[0];
    let hydrated0 = hydrate_head_snapshot(&dev_c_db, &dev_c_cas, *sid0, hid0).unwrap();
    assert_eq!(hydrated0.artifacts[0].bytes, *expected0);

    let inv_c: Vec<String> = std::fs::read_to_string(&invocations_log)
        .unwrap()
        .lines()
        .map(ToString::to_string)
        .collect();
    let copy_get_c: Vec<&String> = inv_c
        .iter()
        .filter(|l| l.starts_with("copy --files-from-raw "))
        .collect();
    let cat_c: Vec<&String> = inv_c.iter().filter(|l| l.starts_with("cat ")).collect();

    assert_eq!(
        copy_get_c.len(),
        3,
        "Eager cold pull of 15 WALs + 15 Text packfiles + 15 multi-chunk Mirror packfiles MUST issue exactly 3 batch `rclone copy --files-from-raw` calls, got: {inv_c:?}"
    );
    assert_eq!(
        cat_c.len(),
        1,
        "Eager cold pull must still only call `rclone cat` once for `v2/vault.json`, got: {cat_c:?}"
    );
}
