//! Cross-crate End-to-End Integration Tests for Mode B Enterprise Client (`huma-storage::mode_b`)
//! against the real in-process `huma-server` Axum router and a local SigV4-verifying Mock S3 server.
//!
//! Covers:
//! 1. Two-device full Mode B sync + lazy `OnDemand` hydration + byte-for-byte mirror restore +
//!    org-wide enterprise instant deduplication (`alreadyPresent: true`, 0 redundant PUTs).
//! 2. Real-time SSE (`GET /v2/sync/stream`) notification delivered within `< 1s` + clean cancellation.
//! 3. Enterprise KMS (`POST /v2/kms/unwrap`) `HUMAENC2` encryption at rest + server search +
//!    Zero-Knowledge E2EE privacy guard + RBAC isolation + immediate `403` offboarding revocation.

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::get;
use axum::Router;
use huma_core::cas::{CasStore, LocalCasStore};
use huma_core::crypto::envelope::has_humaenc2_magic;
use huma_core::crypto::providers::{Argon2Config, PassphraseKeyProvider};
use huma_core::db::V2Database;
use huma_core::dlp::DefaultDlpScanner;
use huma_core::fingerprint::ProjectIdentity;
use huma_core::hlc::HlcClock;
use huma_core::ids::{HarnessId, OrgId, ProjectId};
use huma_core::ingest::{
    hydrate_head_snapshot, ingest_exported_session, IngestArtifact, IngestRequest, IngestTurn,
};
use huma_core::model::{
    ArtifactKind, EncTier, KeyScope, ProjectKind, SnapshotKind, TurnRole, TurnStatus, TurnType,
};
use huma_core::traits::DlpPolicy;
use huma_server::{
    build_router, AdminProjectRequest, AdminRbacGrantRequest, KmsRevokeRequest, KmsRotateRequest,
    PresignSigner, Role, S3PresignConfig, ServerState, SqliteCatalogStore, ALL_PROJECTS_WILDCARD,
};
use huma_storage::{
    mode_b_org_key_scope, mode_b_org_vault_scope_key, resolve_mode_b_passphrase_cipher,
    CipherMode, HydrationMode, ModeBConfig, ModeBObjectKind, ModeBPresignObjectSpec,
    ModeBServerCatalog, ModeBSyncEngine, PresignOp, RemoteKind, SyncCatalog, SyncCursorSet,
};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio::net::TcpListener;

// ---------------------------------------------------------------------------
// In-Process SigV4-Verifying Mock S3 Object Store Server
// ---------------------------------------------------------------------------

#[derive(Clone, Default)]
struct MockS3State {
    objects: Arc<RwLock<HashMap<String, Vec<u8>>>>,
    put_count: Arc<AtomicUsize>,
    get_count: Arc<AtomicUsize>,
}

impl MockS3State {
    fn put_count(&self) -> usize {
        self.put_count.load(Ordering::SeqCst)
    }

    fn get_count(&self) -> usize {
        self.get_count.load(Ordering::SeqCst)
    }

    fn snapshot_objects(&self) -> HashMap<String, Vec<u8>> {
        self.objects
            .read()
            .expect("mock S3 objects lock poisoned")
            .clone()
    }
}

fn verify_sigv4_presigned_request(
    headers: &HeaderMap,
    query: &HashMap<String, String>,
) -> Result<(), (StatusCode, &'static str)> {
    // Presigned S3 URLs must NEVER receive huma-server's Bearer token!
    if headers.contains_key(header::AUTHORIZATION) {
        return Err((
            StatusCode::FORBIDDEN,
            "unexpected Authorization header on SigV4 presigned URL",
        ));
    }
    if query.get("X-Amz-Algorithm").map(String::as_str) != Some("AWS4-HMAC-SHA256") {
        return Err((StatusCode::FORBIDDEN, "missing or invalid X-Amz-Algorithm"));
    }
    if query
        .get("X-Amz-Credential")
        .is_none_or(|v| v.trim().is_empty())
    {
        return Err((StatusCode::FORBIDDEN, "missing X-Amz-Credential"));
    }
    if query.get("X-Amz-Date").is_none_or(|v| v.trim().is_empty()) {
        return Err((StatusCode::FORBIDDEN, "missing X-Amz-Date"));
    }
    if query
        .get("X-Amz-Expires")
        .is_none_or(|v| v.parse::<u64>().is_err())
    {
        return Err((StatusCode::FORBIDDEN, "missing or invalid X-Amz-Expires"));
    }
    if query.get("X-Amz-SignedHeaders").map(String::as_str) != Some("host") {
        return Err((StatusCode::FORBIDDEN, "missing X-Amz-SignedHeaders=host"));
    }
    let sig = query
        .get("X-Amz-Signature")
        .map(String::as_str)
        .unwrap_or("");
    if sig.len() != 64 || !sig.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err((StatusCode::FORBIDDEN, "missing or malformed X-Amz-Signature"));
    }
    Ok(())
}

async fn mock_s3_put(
    State(state): State<MockS3State>,
    Path(key): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
    body: Bytes,
) -> impl IntoResponse {
    if let Err(err) = verify_sigv4_presigned_request(&headers, &query) {
        return err.into_response();
    }
    state.put_count.fetch_add(1, Ordering::SeqCst);
    state
        .objects
        .write()
        .expect("mock S3 objects lock poisoned")
        .insert(key, body.to_vec());
    (StatusCode::OK, [(header::ETAG, "\"mock-etag\"")]).into_response()
}

async fn mock_s3_get(
    State(state): State<MockS3State>,
    Path(key): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if let Err(err) = verify_sigv4_presigned_request(&headers, &query) {
        return err.into_response();
    }
    state.get_count.fetch_add(1, Ordering::SeqCst);
    let found = state
        .objects
        .read()
        .expect("mock S3 objects lock poisoned")
        .get(&key)
        .cloned();
    match found {
        Some(bytes) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/octet-stream")],
            bytes,
        )
            .into_response(),
        None => (StatusCode::NOT_FOUND, "NoSuchKey").into_response(),
    }
}

// ---------------------------------------------------------------------------
// Combined In-Process E2E Harness (`huma-server` + `MockS3Server`)
// ---------------------------------------------------------------------------

struct ModeBE2eHarness {
    server_url: String,
    state: ServerState,
    s3: MockS3State,
    admin_http: reqwest::Client,
    _tempdir: TempDir,
    _server_handle: tokio::task::JoinHandle<()>,
    _s3_handle: tokio::task::JoinHandle<()>,
}

impl ModeBE2eHarness {
    async fn start() -> Self {
        let tempdir = tempfile::tempdir().expect("create tempdir");

        // 1. Spin up lightweight in-process Mock S3 server on 127.0.0.1:0
        let s3_state = MockS3State::default();
        let s3_router = Router::new()
            .route("/*key", get(mock_s3_get).put(mock_s3_put))
            .with_state(s3_state.clone());
        let s3_listener = TcpListener::bind("127.0.0.1:0".parse::<SocketAddr>().unwrap())
            .await
            .expect("bind mock S3");
        let s3_addr = s3_listener.local_addr().expect("mock S3 local_addr");
        let s3_handle = tokio::spawn(async move {
            let _ = axum::serve(s3_listener, s3_router).await;
        });

        // 2. Spin up real in-process `huma-server` configured to presign against Mock S3
        let db_path = tempdir.path().join("catalog.db");
        let store = Arc::new(
            SqliteCatalogStore::open(&db_path, 4, 64).expect("open SqliteCatalogStore"),
        );
        let presigner = PresignSigner::new(S3PresignConfig {
            bucket: "huma-e2e-bucket".to_string(),
            region: "us-east-1".to_string(),
            endpoint: Some(format!("http://{s3_addr}")),
            prefix: "corp".to_string(),
            path_style: true,
            access_key_id: "AKIAIOSFODNN7EXAMPLE".to_string(),
            secret_access_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".to_string(),
            session_token: None,
            default_ttl_secs: 900,
        })
        .expect("build PresignSigner");

        let state = ServerState::new(store, presigner, "corp".to_string(), 1024);
        let router = build_router(state.clone());
        let listener = TcpListener::bind("127.0.0.1:0".parse::<SocketAddr>().unwrap())
            .await
            .expect("bind huma-server");
        let addr = listener.local_addr().expect("huma-server local_addr");
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let admin_http = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(15))
            .build()
            .expect("build admin reqwest client");

        Self {
            server_url: format!("http://{addr}"),
            state,
            s3: s3_state,
            admin_http,
            _tempdir: tempdir,
            _server_handle: server_handle,
            _s3_handle: s3_handle,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.server_url, path)
    }
}

struct DeviceNode {
    device_id: String,
    _tmp: TempDir,
    db: V2Database,
    cas: LocalCasStore,
    clock: Arc<HlcClock>,
    catalog: Arc<ModeBServerCatalog>,
    engine: ModeBSyncEngine,
}

impl DeviceNode {
    fn new(
        server_url: &str,
        bearer_token: &str,
        org_id: Option<&str>,
        project_id: &str,
        device_id: &str,
        hydration_mode: HydrationMode,
        cipher_mode: CipherMode,
    ) -> Self {
        let tmp = tempfile::tempdir().expect("device tempdir");
        let db = V2Database::open(tmp.path().join("index.db")).expect("open device db");
        let cas = LocalCasStore::open(tmp.path()).expect("open device cas");
        let clock = Arc::new(HlcClock::for_device(device_id));

        let mut cfg = ModeBConfig::new(server_url, bearer_token, project_id, device_id)
            .with_hydration_mode(hydration_mode)
            .with_cipher_mode(cipher_mode)
            .with_timeout_secs(15);
        if let Some(org) = org_id {
            cfg = cfg.with_org_id(org);
        }

        let catalog = Arc::new(ModeBServerCatalog::new(cfg).expect("create ModeBServerCatalog"));
        let engine = ModeBSyncEngine::with_remote_name(Arc::clone(&catalog), "enterprise")
            .with_clock(Arc::clone(&clock));

        Self {
            device_id: device_id.to_string(),
            _tmp: tmp,
            db,
            cas,
            clock,
            catalog,
            engine,
        }
    }
}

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
        git_root_commit: Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string()),
        git_remote_url: Some(format!("github.com/acme/{name}")),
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
// Test 1: Two-Device Full Mode B Sync + Lazy Hydration + Enterprise Instant Dedup
// ---------------------------------------------------------------------------

#[tokio::test]
async fn two_device_mode_b_sync_lazy_hydration_and_enterprise_instant_dedup() {
    let h = ModeBE2eHarness::start().await;
    let org = OrgId::new("acme-sync").unwrap();
    let project_id = "git-modeb00000000001";
    let proj_identity = make_project_identity(project_id, "enterprise-monorepo");
    let dlp = DefaultDlpScanner::new();
    let policy = DlpPolicy::enterprise_default();

    h.state
        .seed_principal(
            "tok-dev-a",
            "dev-a",
            org.clone(),
            vec![Role::ProjectWriter],
            vec![(project_id.to_string(), Role::ProjectWriter)],
        )
        .await
        .unwrap();
    h.state
        .seed_principal(
            "tok-dev-b",
            "dev-b",
            org.clone(),
            vec![Role::ProjectWriter],
            vec![(project_id.to_string(), Role::ProjectWriter)],
        )
        .await
        .unwrap();
    h.state
        .seed_principal(
            "tok-dev-c",
            "dev-c",
            org.clone(),
            vec![Role::ProjectWriter],
            vec![(project_id.to_string(), Role::ProjectWriter)],
        )
        .await
        .unwrap();

    let dev_a = DeviceNode::new(
        &h.server_url,
        "tok-dev-a",
        Some(org.as_str()),
        project_id,
        "macbook-a",
        HydrationMode::OnDemand,
        CipherMode::Plaintext,
    );
    let dev_b = DeviceNode::new(
        &h.server_url,
        "tok-dev-b",
        Some(org.as_str()),
        project_id,
        "linux-b",
        HydrationMode::OnDemand,
        CipherMode::Plaintext,
    );

    // 0. Health probe via ModeBServerCatalog
    let health = dev_a.catalog.health().await.unwrap();
    assert!(health.ok);
    assert_eq!(health.kind, RemoteKind::HumaServer);

    // 1. Device A ingests a session with turns + a large multi-chunk native mirror (~1.25 MiB,
    //    guaranteed > FASTCDC_MAX_SIZE = 1 MiB so FastCDC always produces multiple chunks!)
    let mirror_bytes = deterministic_pseudo_random_bytes(1280 * 1024, 0xCAFE_BABE_1234_5678);
    let ingest_a = ingest_exported_session(
        &IngestRequest {
            org_id: org.clone(),
            device_id: dev_a.device_id.clone(),
            harness: HarnessId::ClaudeCode,
            conversation_id: Some("conv-modeb-001".to_string()),
            title: "Mode B Distributed Architecture Sync".to_string(),
            project_identity_override: Some(proj_identity.clone()),
            created_at: "2026-12-03T12:00:00Z".to_string(),
            updated_at: "2026-12-03T12:01:00Z".to_string(),
            turns: vec![
                make_turn(
                    0,
                    TurnRole::User,
                    "Design the presigned direct-to-S3 control plane separation.",
                    "2026-12-03T12:00:10Z",
                ),
                make_turn(
                    1,
                    TurnRole::Assistant,
                    "Implemented ModeBSyncEngine with FastCDC lazy hydration and instant dedup.",
                    "2026-12-03T12:00:45Z",
                ),
            ],
            tags: vec!["enterprise".to_string(), "mode-b".to_string()],
            artifacts: vec![IngestArtifact {
                relative_path: "native/state.db".to_string(),
                artifact_kind: ArtifactKind::NativeMirror,
                bytes: mirror_bytes.clone(),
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

    let snap_a = dev_a
        .db
        .get_snapshot(&ingest_a.snapshot_hash)
        .unwrap()
        .expect("snapshot on Device A");
    let mirror_chunks = snap_a.artifacts[0].chunk_hashes.clone();
    assert!(
        mirror_chunks.len() >= 2,
        "1.25 MiB mirror must split into multiple FastCDC chunks, got {}",
        mirror_chunks.len()
    );

    // 2. Device A runs sync_once -> uploads pack + chunks directly to Mock S3 via SigV4 presigned PUT
    let sync_a = dev_a
        .engine
        .sync_once(&dev_a.db, &dev_a.cas, project_id)
        .await
        .unwrap();
    assert!(sync_a.pushed_events >= 3);
    assert_eq!(sync_a.pulled_events, 0);
    assert_eq!(sync_a.uploaded_objects, 1 + mirror_chunks.len());
    assert_eq!(sync_a.deduped_objects, 0);
    assert_eq!(sync_a.server_seq, 1);
    assert_eq!(h.s3.put_count(), 1 + mirror_chunks.len());

    // 3. Device B runs sync_once (OnDemand default) -> pulls metadata & turns, skips mirror chunks!
    let sync_b = dev_b
        .engine
        .sync_once(&dev_b.db, &dev_b.cas, project_id)
        .await
        .unwrap();
    assert_eq!(sync_b.pushed_events, 0);
    assert_eq!(sync_b.pulled_events, sync_a.pushed_events);
    assert_eq!(sync_b.downloaded_objects, 1, "OnDemand pull must ONLY download the .hpack");
    assert_eq!(sync_b.server_seq, 1);
    assert_eq!(sync_b.turns_indexed, 2);
    assert_eq!(sync_b.snapshots_indexed, 1);

    // Metadata, tags, and turns are immediately searchable in Device B's local SQLite + FTS5
    let sess_b = dev_b
        .db
        .get_session(ingest_a.session_id)
        .unwrap()
        .expect("session synced to Device B");
    assert_eq!(sess_b.title, "Mode B Distributed Architecture Sync");
    let search_b = dev_b
        .db
        .search_sessions_and_turns("FastCDC lazy hydration", 10)
        .unwrap();
    assert_eq!(search_b.turns.len(), 1);
    assert_eq!(
        dev_b.db.list_active_session_tags(ingest_a.session_id).unwrap(),
        vec!["enterprise", "mode-b"]
    );

    // Large native mirror MUST remain unhydrated on Device B prior to hydrate_head!
    let head_b_before = dev_b
        .db
        .get_head(ingest_a.session_id, &ingest_a.head_id)
        .unwrap()
        .expect("head synced to Device B");
    assert!(head_b_before.has_native_mirror);
    assert!(
        !head_b_before.native_mirror_hydrated,
        "OnDemand pull must NOT eagerly hydrate native mirror"
    );
    for ch in &mirror_chunks {
        assert!(!dev_b.cas.has_chunk(ch.as_str()));
    }

    // Immediate second sync_once on Device B is a zero-traffic no-op
    let gets_before_noop = h.s3.get_count();
    let noop_b = dev_b
        .engine
        .sync_once(&dev_b.db, &dev_b.cas, project_id)
        .await
        .unwrap();
    assert_eq!(noop_b.pulled_events, 0);
    assert_eq!(noop_b.downloaded_objects, 0);
    assert_eq!(h.s3.get_count(), gets_before_noop);

    // 4. Device B calls hydrate_head -> presigned GET fetches exact mirror chunks & marks hydrated = true!
    let hydrated_rep = dev_b
        .engine
        .hydrate_head(&dev_b.db, &dev_b.cas, ingest_a.session_id, &ingest_a.head_id)
        .await
        .unwrap();
    assert_eq!(hydrated_rep.chunks_fetched, mirror_chunks.len());
    assert_eq!(hydrated_rep.chunks_already_local, 0);
    assert!(hydrated_rep.native_mirror_hydrated);

    let head_b_after = dev_b
        .db
        .get_head(ingest_a.session_id, &ingest_a.head_id)
        .unwrap()
        .unwrap();
    assert!(head_b_after.native_mirror_hydrated);

    let materialized =
        hydrate_head_snapshot(&dev_b.db, &dev_b.cas, ingest_a.session_id, &ingest_a.head_id)
            .unwrap();
    assert_eq!(materialized.artifacts.len(), 1);
    assert!(materialized.artifacts[0].hydrated);
    assert_eq!(
        materialized.artifacts[0].bytes, mirror_bytes,
        "hydrated native mirror must match original bytes bit-for-bit!"
    );

    // 5. Verify Enterprise Instant Dedup:
    // (a) Direct presign_objects(Put) for identical chunks returns alreadyPresent=true, url=None!
    let chunk_specs: Vec<ModeBPresignObjectSpec> = mirror_chunks
        .iter()
        .map(|h| ModeBPresignObjectSpec {
            kind: ModeBObjectKind::Chunk,
            hash: h.clone(),
            size_bytes: None,
        })
        .collect();
    let pre_dedup = dev_b
        .catalog
        .presign_objects(PresignOp::Put, &chunk_specs)
        .await
        .unwrap();
    assert_eq!(pre_dedup.deduped_count, mirror_chunks.len());
    for item in &pre_dedup.items {
        assert!(item.already_present);
        assert!(
            item.url.is_none(),
            "alreadyPresent object must omit presigned PUT URL"
        );
    }

    // (b) Brand-new Device C (empty local remote_objects!) pushes a new session carrying the EXACT
    //     same 1.25 MiB native mirror -> server dedups EVERY chunk (0 redundant chunk PUTs to S3)!
    let dev_c = DeviceNode::new(
        &h.server_url,
        "tok-dev-c",
        Some(org.as_str()),
        project_id,
        "workstation-c",
        HydrationMode::OnDemand,
        CipherMode::Plaintext,
    );
    let _ingest_c = ingest_exported_session(
        &IngestRequest {
            org_id: org.clone(),
            device_id: dev_c.device_id.clone(),
            harness: HarnessId::Codex,
            conversation_id: Some("conv-modeb-dedup-c".to_string()),
            title: "Independent Device C Sharing Identical Mirror".to_string(),
            project_identity_override: Some(proj_identity),
            created_at: "2026-12-03T12:05:00Z".to_string(),
            updated_at: "2026-12-03T12:05:30Z".to_string(),
            turns: vec![make_turn(
                0,
                TurnRole::User,
                "Verify zero redundant S3 PUTs for shared chunks.",
                "2026-12-03T12:05:10Z",
            )],
            artifacts: vec![IngestArtifact {
                relative_path: "native/state.db".to_string(),
                artifact_kind: ArtifactKind::NativeMirror,
                bytes: mirror_bytes,
                mime_type: Some("application/x-sqlite3".to_string()),
            }],
            snapshot_kind: SnapshotKind::HeadLatest,
            ..Default::default()
        },
        &dev_c.db,
        &dev_c.cas,
        &dev_c.clock,
        &dlp,
        &policy,
    )
    .unwrap();

    let s3_puts_before_c = h.s3.put_count();
    let push_c = dev_c
        .engine
        .push_pending(&dev_c.db, &dev_c.cas, project_id)
        .await
        .unwrap();
    assert_eq!(
        push_c.server_deduped_objects,
        mirror_chunks.len(),
        "every identical FastCDC chunk must be deduped by huma-server"
    );
    assert_eq!(
        push_c.uploaded_objects, 1,
        "ONLY the single new .hpack should be uploaded to S3"
    );
    assert_eq!(
        h.s3.put_count(),
        s3_puts_before_c + 1,
        "Mock S3 must receive 0 redundant chunk PUTs!"
    );

    // (c) Verify SyncCatalog trait methods on ModeBServerCatalog directly
    let pulled_via_trait = dev_b
        .catalog
        .pull_events(&SyncCursorSet::default())
        .await
        .unwrap();
    assert!(pulled_via_trait.events.len() >= sync_a.pushed_events + push_c.pushed_events);
    let pack_wire = dev_b
        .catalog
        .fetch_pack(ingest_a.pack_hash.as_str())
        .await
        .unwrap();
    assert!(!pack_wire.is_empty());
}

// ---------------------------------------------------------------------------
// Test 2: SSE Real-Time Notification (< 1s delivery & clean cancellation)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn sse_realtime_notification_delivers_live_event_within_one_second() {
    let h = ModeBE2eHarness::start().await;
    let org = OrgId::new("acme-sse-e2e").unwrap();
    let proj_live = "git-sse0000000000101";
    let proj_restricted = "git-sse0000000000102";
    let proj_identity = make_project_identity(proj_live, "realtime-repo");
    let dlp = DefaultDlpScanner::new();
    let policy = DlpPolicy::enterprise_default();

    h.state
        .seed_principal(
            "tok-sse-a",
            "alice-push",
            org.clone(),
            vec![Role::ProjectWriter],
            vec![(proj_live.to_string(), Role::ProjectWriter)],
        )
        .await
        .unwrap();
    h.state
        .seed_principal(
            "tok-sse-b",
            "bob-watch",
            org.clone(),
            vec![Role::ProjectReader],
            vec![(proj_live.to_string(), Role::ProjectReader)],
        )
        .await
        .unwrap();

    let dev_a = DeviceNode::new(
        &h.server_url,
        "tok-sse-a",
        Some(org.as_str()),
        proj_live,
        "laptop-live-a",
        HydrationMode::OnDemand,
        CipherMode::Plaintext,
    );
    let dev_b = DeviceNode::new(
        &h.server_url,
        "tok-sse-b",
        Some(org.as_str()),
        proj_live,
        "laptop-live-b",
        HydrationMode::OnDemand,
        CipherMode::Plaintext,
    );

    // Subscribing to an unauthorized project fails immediately with 403 Forbidden
    let denied = dev_b
        .catalog
        .subscribe_sse(Some(proj_restricted), None)
        .await
        .unwrap_err();
    assert!(
        denied.is_forbidden(),
        "expected HTTP 403 on unauthorized SSE subscribe, got: {denied}"
    );

    // Device B subscribes to live SSE notifications for `proj_live`
    let mut sub = dev_b
        .catalog
        .subscribe_sse(Some(proj_live), None)
        .await
        .unwrap();

    // Device A ingests and pushes an event
    let ingest = ingest_exported_session(
        &IngestRequest {
            org_id: org.clone(),
            device_id: dev_a.device_id.clone(),
            harness: HarnessId::Antigravity,
            conversation_id: Some("conv-sse-live".to_string()),
            title: "Live SSE Trigger Session".to_string(),
            project_identity_override: Some(proj_identity),
            created_at: "2026-12-03T12:10:00Z".to_string(),
            updated_at: "2026-12-03T12:10:05Z".to_string(),
            turns: vec![make_turn(
                0,
                TurnRole::User,
                "Trigger live SSE push event immediately.",
                "2026-12-03T12:10:01Z",
            )],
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

    let t0 = Instant::now();
    let sync_rep = dev_a
        .engine
        .sync_once(&dev_a.db, &dev_a.cas, proj_live)
        .await
        .unwrap();
    assert_eq!(sync_rep.server_seq, 1);

    // Collect live SSE events until we observe the `head_advance` notification — all within < 1s!
    let mut received = Vec::new();
    let head_ev = tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let ev = sub
                .next_event()
                .await
                .expect("SSE stream ended unexpectedly")
                .expect("SSE frame parse error");
            received.push(ev.clone());
            if ev.event_type == "head_advance" {
                return ev;
            }
        }
    })
    .await
    .expect("timed out waiting > 1s for live SSE event");

    let latency = t0.elapsed();
    assert!(
        latency < Duration::from_secs(1),
        "SSE notification latency {latency:?} exceeded 1s SLA"
    );
    assert_eq!(head_ev.project_id.as_str(), proj_live);
    assert_eq!(head_ev.org_id, org);
    assert_eq!(head_ev.server_seq, 1);
    assert_eq!(head_ev.session_id, Some(ingest.session_id));
    assert_eq!(head_ev.head_id, Some(ingest.head_id));
    assert_eq!(head_ev.writer_device_id, "laptop-live-a");

    // Clean cancellation closes the subscription immediately
    sub.cancel();
    assert!(sub.next_event().await.is_none());
}

// ---------------------------------------------------------------------------
// Test 3: Enterprise KMS + Offboarding Revocation + RBAC + E2EE Boundary
// ---------------------------------------------------------------------------

#[tokio::test]
async fn enterprise_kms_unwrap_sync_offboarding_revocation_and_rbac_isolation() {
    let h = ModeBE2eHarness::start().await;
    let org = OrgId::new("acme-kms-e2e").unwrap();
    let proj_kms = ProjectId::new("git-kms0000000000201").unwrap();
    let proj_e2ee = ProjectId::new("git-e2ee000000000202").unwrap();
    let dlp = DefaultDlpScanner::new();
    let policy = DlpPolicy::enterprise_default();

    // Seed OrgAdmin, Alice (ProjectWriter on proj_kms), Bob (ProjectReader on proj_kms),
    // and Charlie (ProjectWriter on proj_e2ee ONLY).
    h.state
        .seed_principal(
            "tok-admin",
            "sec-admin",
            org.clone(),
            vec![Role::OrgAdmin],
            vec![(ALL_PROJECTS_WILDCARD.to_string(), Role::OrgAdmin)],
        )
        .await
        .unwrap();
    h.state
        .seed_principal(
            "tok-alice",
            "alice-eng",
            org.clone(),
            vec![Role::ProjectWriter],
            vec![(proj_kms.to_string(), Role::ProjectWriter)],
        )
        .await
        .unwrap();
    h.state
        .seed_principal(
            "tok-bob",
            "bob-peer",
            org.clone(),
            vec![Role::ProjectReader],
            vec![(proj_kms.to_string(), Role::ProjectReader)],
        )
        .await
        .unwrap();
    h.state
        .seed_principal(
            "tok-charlie",
            "charlie-e2ee",
            org.clone(),
            vec![Role::ProjectWriter],
            vec![(proj_e2ee.to_string(), Role::ProjectWriter)],
        )
        .await
        .unwrap();

    // Configure proj_kms as EnterpriseKms and proj_e2ee as Zero-Knowledge E2EE
    for (pid, name, tier) in [
        (&proj_kms, "Enterprise KMS Core", EncTier::EnterpriseKms),
        (&proj_e2ee, "Zero-Knowledge Vault", EncTier::E2eePassphrase),
    ] {
        let resp = h
            .admin_http
            .post(h.url("/v2/admin/projects"))
            .header("Authorization", "Bearer tok-admin")
            .json(&AdminProjectRequest {
                project_id: pid.clone(),
                name: Some(name.to_string()),
                enc_tier: tier,
            })
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
    }

    // Provision Enterprise KMS DEK v1 for proj_kms
    let rot_resp = h
        .admin_http
        .post(h.url("/v2/admin/kms/rotate"))
        .header("Authorization", "Bearer tok-admin")
        .json(&KmsRotateRequest {
            project_id: Some(proj_kms.clone()),
            scope: None,
            kek_ref: Some("kms://acme/enterprise-master".to_string()),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(rot_resp.status(), reqwest::StatusCode::OK);

    // Zero-Knowledge boundary check: KMS rotation on proj_e2ee is rejected with 403!
    let e2ee_rot = h
        .admin_http
        .post(h.url("/v2/admin/kms/rotate"))
        .header("Authorization", "Bearer tok-admin")
        .json(&KmsRotateRequest {
            project_id: Some(proj_e2ee.clone()),
            scope: None,
            kek_ref: None,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(e2ee_rot.status(), reqwest::StatusCode::FORBIDDEN);

    let alice = DeviceNode::new(
        &h.server_url,
        "tok-alice",
        Some(org.as_str()),
        proj_kms.as_str(),
        "alice-mac",
        HydrationMode::OnDemand,
        CipherMode::enterprise_kms(),
    );
    let bob = DeviceNode::new(
        &h.server_url,
        "tok-bob",
        Some(org.as_str()),
        proj_kms.as_str(),
        "bob-linux",
        HydrationMode::OnDemand,
        CipherMode::enterprise_kms(),
    );
    let admin_node = DeviceNode::new(
        &h.server_url,
        "tok-admin",
        Some(org.as_str()),
        proj_kms.as_str(),
        "admin-box",
        HydrationMode::OnDemand,
        CipherMode::enterprise_kms(),
    );

    // 1. Alice unwraps active DEK & explicit v1 DEK via ModeBServerCatalog::unwrap_project_dek
    let dek_active = alice
        .catalog
        .unwrap_project_dek(proj_kms.as_str(), None)
        .await
        .unwrap();
    let dek_v1 = alice
        .catalog
        .unwrap_project_dek(proj_kms.as_str(), Some(1))
        .await
        .unwrap();
    assert_eq!(dek_active.key_id(), format!("proj:{proj_kms}:v1"));
    assert_eq!(dek_active.key_bytes(), dek_v1.key_bytes());
    assert_eq!(dek_active.enc_tier(), EncTier::EnterpriseKms);

    // 2. Alice ingests & encrypts a session with Enterprise KMS and syncs to huma-server + Mock S3
    let secret_phrase = "KMS_CONFIDENTIAL_ENTERPRISE_LAUNCH_PLAN";
    let kms_mirror = deterministic_pseudo_random_bytes(180 * 1024, 0xDEAD_BEEF_4242);
    let alice_ingest = ingest_exported_session(
        &IngestRequest {
            org_id: org.clone(),
            device_id: alice.device_id.clone(),
            harness: HarnessId::ClaudeCode,
            conversation_id: Some("conv-kms-001".to_string()),
            title: "Enterprise KMS Encrypted Roadmap".to_string(),
            project_identity_override: Some(make_project_identity(
                proj_kms.as_str(),
                "enterprise-kms-core",
            )),
            created_at: "2026-12-03T12:20:00Z".to_string(),
            updated_at: "2026-12-03T12:20:30Z".to_string(),
            turns: vec![make_turn(
                0,
                TurnRole::User,
                format!("Prepare launch checklist for {secret_phrase}."),
                "2026-12-03T12:20:10Z",
            )],
            artifacts: vec![IngestArtifact {
                relative_path: "native/kms.db".to_string(),
                artifact_kind: ArtifactKind::NativeMirror,
                bytes: kms_mirror.clone(),
                mime_type: Some("application/x-sqlite3".to_string()),
            }],
            snapshot_kind: SnapshotKind::HeadLatest,
            ..Default::default()
        },
        &alice.db,
        &alice.cas,
        &alice.clock,
        &dlp,
        &policy,
    )
    .unwrap();

    let alice_sync = alice
        .engine
        .sync_once(&alice.db, &alice.cas, proj_kms.as_str())
        .await
        .unwrap();
    assert!(alice_sync.uploaded_objects >= 2);
    assert_eq!(alice_sync.server_seq, 1);

    // Verify EVERY object stored in Mock S3 is HUMAENC2 ciphertext (zero plaintext leakage!)
    let stored = h.s3.snapshot_objects();
    assert!(!stored.is_empty());
    for (key, bytes) in &stored {
        assert!(
            has_humaenc2_magic(bytes),
            "Enterprise KMS object '{key}' MUST be HUMAENC2 encrypted in S3!"
        );
        assert!(
            !String::from_utf8_lossy(bytes).contains(secret_phrase),
            "S3 ciphertext '{key}' MUST NOT contain plaintext!"
        );
    }

    // Bob (authorized ProjectReader) pulls, decrypts via KMS unwrap, hydrates mirror, & searches server
    let bob_sync = bob
        .engine
        .sync_once(&bob.db, &bob.cas, proj_kms.as_str())
        .await
        .unwrap();
    assert_eq!(bob_sync.pulled_events, alice_sync.pushed_events);
    assert_eq!(bob_sync.turns_indexed, 1);
    let bob_hyd = bob
        .engine
        .hydrate_head(&bob.db, &bob.cas, alice_ingest.session_id, &alice_ingest.head_id)
        .await
        .unwrap();
    assert!(bob_hyd.native_mirror_hydrated);
    let bob_mat = hydrate_head_snapshot(
        &bob.db,
        &bob.cas,
        alice_ingest.session_id,
        &alice_ingest.head_id,
    )
    .unwrap();
    assert_eq!(bob_mat.artifacts[0].bytes, kms_mirror);

    // Enterprise KMS project supports server-side search via ModeBServerCatalog::search_server
    let srv_search = bob
        .catalog
        .search_server(secret_phrase, Some(proj_kms.as_str()), Some(10))
        .await
        .unwrap();
    assert!(
        !srv_search.turns.is_empty(),
        "Enterprise KMS synced turns should be searchable via GET /v2/search"
    );

    // 3. RBAC Isolation + Zero-Knowledge E2EE check (Charlie lacks proj_kms access!)
    let e2ee_provider = Arc::new(
        PassphraseKeyProvider::with_config("zero-knowledge-secret", Argon2Config::fast_for_tests())
            .unwrap(),
    );
    let charlie = DeviceNode::new(
        &h.server_url,
        "tok-charlie",
        Some(org.as_str()),
        proj_e2ee.as_str(),
        "charlie-mac",
        HydrationMode::OnDemand,
        CipherMode::e2ee_passphrase(e2ee_provider, KeyScope::Project(proj_e2ee.clone())),
    );

    let charlie_kms_err = charlie
        .catalog
        .unwrap_project_dek(proj_kms.as_str(), None)
        .await
        .unwrap_err();
    assert!(
        charlie_kms_err.is_forbidden(),
        "unauthorized user unwrap_project_dek must fail with 403, got: {charlie_kms_err}"
    );
    let charlie_pull_err = charlie
        .catalog
        .pull_events_page(Some(proj_kms.as_str()), 0, None)
        .await
        .unwrap_err();
    assert!(
        charlie_pull_err.is_forbidden(),
        "unauthorized user pull_events must fail with 403, got: {charlie_pull_err}"
    );

    // Charlie syncs a Zero-Knowledge E2EE session -> encrypted in S3 and NEVER indexed in server search
    let zk_secret = "ZERO_KNOWLEDGE_CLIENT_ONLY_SECRET_TOKEN";
    ingest_exported_session(
        &IngestRequest {
            org_id: org.clone(),
            device_id: charlie.device_id.clone(),
            harness: HarnessId::Codex,
            conversation_id: Some("conv-zk-001".to_string()),
            title: "Top Secret E2EE Plan".to_string(),
            project_identity_override: Some(make_project_identity(
                proj_e2ee.as_str(),
                "zk-vault",
            )),
            created_at: "2026-12-03T12:25:00Z".to_string(),
            updated_at: "2026-12-03T12:25:10Z".to_string(),
            turns: vec![make_turn(
                0,
                TurnRole::User,
                format!("Never index {zk_secret} on the server."),
                "2026-12-03T12:25:05Z",
            )],
            snapshot_kind: SnapshotKind::HeadLatest,
            ..Default::default()
        },
        &charlie.db,
        &charlie.cas,
        &charlie.clock,
        &dlp,
        &policy,
    )
    .unwrap();
    let charlie_sync = charlie
        .engine
        .sync_once(&charlie.db, &charlie.cas, proj_e2ee.as_str())
        .await
        .unwrap();
    assert!(charlie_sync.uploaded_objects >= 1);

    let zk_search = charlie
        .catalog
        .search_server(zk_secret, Some(proj_e2ee.as_str()), Some(10))
        .await
        .unwrap();
    assert!(
        zk_search.turns.is_empty() && zk_search.sessions.is_empty(),
        "Zero-Knowledge E2EE project MUST NEVER appear in server search results!"
    );

    // 4. Offboarding Revocation: Admin revokes Alice via `/v2/admin/kms/revoke`
    let revoke_kms_resp = h
        .admin_http
        .post(h.url("/v2/admin/kms/revoke"))
        .header("Authorization", "Bearer tok-admin")
        .json(&KmsRevokeRequest {
            actor_id: Some("alice-eng".to_string()),
            key_id: None,
            kek_ref: None,
            reason: Some("employee offboarding".to_string()),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(revoke_kms_resp.status(), reqwest::StatusCode::OK);

    // Alice's unwrap_project_dek MUST IMMEDIATELY fail with 403 Forbidden (SERVER_KMS_DENIED)!
    let unwrap_after_revoke = alice
        .catalog
        .unwrap_project_dek(proj_kms.as_str(), None)
        .await
        .unwrap_err();
    assert!(
        unwrap_after_revoke.is_forbidden(),
        "revoked principal unwrap_project_dek must fail with 403, got: {unwrap_after_revoke}"
    );
    assert!(
        unwrap_after_revoke.to_string().contains("SERVER_KMS_DENIED"),
        "expected SERVER_KMS_DENIED error code, got: {unwrap_after_revoke}"
    );

    // Admin pushes a new KMS-encrypted session; Alice's ModeBSyncEngine::pull_remote MUST fail with 403
    // when attempting to unwrap the DEK to decrypt the new pack!
    ingest_exported_session(
        &IngestRequest {
            org_id: org.clone(),
            device_id: admin_node.device_id.clone(),
            harness: HarnessId::ClaudeCode,
            conversation_id: Some("conv-kms-post-offboard".to_string()),
            title: "Post-Offboarding Confidential Update".to_string(),
            project_identity_override: Some(make_project_identity(
                proj_kms.as_str(),
                "enterprise-kms-core",
            )),
            created_at: "2026-12-03T12:30:00Z".to_string(),
            updated_at: "2026-12-03T12:30:10Z".to_string(),
            turns: vec![make_turn(
                0,
                TurnRole::User,
                "Secret update after Alice left the company.",
                "2026-12-03T12:30:05Z",
            )],
            snapshot_kind: SnapshotKind::HeadLatest,
            ..Default::default()
        },
        &admin_node.db,
        &admin_node.cas,
        &admin_node.clock,
        &dlp,
        &policy,
    )
    .unwrap();
    admin_node
        .engine
        .push_pending(&admin_node.db, &admin_node.cas, proj_kms.as_str())
        .await
        .unwrap();

    let alice_pull_decrypt_err = alice
        .engine
        .pull_remote(&alice.db, &alice.cas, proj_kms.as_str())
        .await
        .unwrap_err();
    assert!(
        alice_pull_decrypt_err.is_forbidden(),
        "revoked principal pull_remote must fail with 403 on KMS unwrap, got: {alice_pull_decrypt_err}"
    );

    // Revoke Alice's RBAC grant on proj_kms as part of offboarding -> direct pull_events fails with 403!
    let revoke_rbac_resp = h
        .admin_http
        .post(h.url("/v2/admin/rbac/grants"))
        .header("Authorization", "Bearer tok-admin")
        .json(&AdminRbacGrantRequest {
            actor_id: "alice-eng".to_string(),
            bearer_token: None,
            org_roles: None,
            project_id: Some(proj_kms.to_string()),
            role: None,
            revoke: true,
            revoke_token: false,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(revoke_rbac_resp.status(), reqwest::StatusCode::OK);

    let alice_pull_events_err = alice
        .catalog
        .pull_events(&SyncCursorSet::default())
        .await
        .unwrap_err();
    assert!(
        alice_pull_events_err.is_forbidden(),
        "offboarded principal pull_events must fail with 403, got: {alice_pull_events_err}"
    );
    assert!(
        alice_pull_events_err.to_string().contains("SERVER_FORBIDDEN"),
        "expected SERVER_FORBIDDEN error code, got: {alice_pull_events_err}"
    );

    // Active teammate Bob continues unwrapping DEK and pulling new encrypted commits without interruption!
    let bob_dek = bob
        .catalog
        .unwrap_project_dek(proj_kms.as_str(), None)
        .await
        .unwrap();
    assert_eq!(bob_dek.key_id(), format!("proj:{proj_kms}:v1"));
    let bob_pull2 = bob
        .engine
        .pull_remote(&bob.db, &bob.cas, proj_kms.as_str())
        .await
        .unwrap();
    assert!(bob_pull2.pulled_events >= 2);
    assert_eq!(bob_pull2.turns_indexed, 1);
}

// ---------------------------------------------------------------------------
// Test 4 (P0-3): Real 2-Device Mode B Zero-Knowledge `e2ee-passphrase` Sync
// ---------------------------------------------------------------------------

#[tokio::test]
async fn two_device_mode_b_e2ee_passphrase_vault_key_sync_and_decrypt() {
    let h = ModeBE2eHarness::start().await;
    let org = OrgId::new("acme-zk-2dev").unwrap();
    let project_id = ProjectId::new("git-zk2dev0000000001").unwrap();
    let passphrase = "shared-zero-knowledge-team-passphrase";
    let dlp = DefaultDlpScanner::new();
    let policy = DlpPolicy::enterprise_default();

    // Seed Device A (ProjectWriter) and Device B (ProjectReader — read-only teammate on second device!)
    h.state
        .seed_principal(
            "tok-zk-dev-a",
            "alice-zk",
            org.clone(),
            vec![Role::ProjectWriter],
            vec![(project_id.to_string(), Role::ProjectWriter)],
        )
        .await
        .unwrap();
    h.state
        .seed_principal(
            "tok-zk-dev-b",
            "bob-zk",
            org.clone(),
            vec![Role::ProjectReader],
            vec![(project_id.to_string(), Role::ProjectReader)],
        )
        .await
        .unwrap();

    // 0. Verify atomic first-writer-wins on PUT /v2/vault/key + RBAC on reader/cross-org
    let bootstrap_a = ModeBServerCatalog::new(
        ModeBConfig::new(&h.server_url, "tok-zk-dev-a", project_id.as_str(), "mac-a")
            .with_timeout_secs(15),
    )
    .unwrap();
    let bootstrap_b = ModeBServerCatalog::new(
        ModeBConfig::new(&h.server_url, "tok-zk-dev-b", project_id.as_str(), "linux-b")
            .with_timeout_secs(15),
    )
    .unwrap();

    // Initially remote has no vault key
    let init_get = bootstrap_a
        .get_vault_key(Some(project_id.as_str()), None)
        .await
        .unwrap();
    assert_eq!(init_get.org_id, org);
    assert_eq!(init_get.scope_key, mode_b_org_vault_scope_key(org.as_str()));
    assert!(init_get.vault_key.is_none());

    // Cross-org scopeKey probe is rejected with 403 Forbidden
    let cross_org_err = bootstrap_a
        .get_vault_key(None, Some("org:other-tenant"))
        .await
        .unwrap_err();
    assert!(cross_org_err.is_forbidden());

    // ProjectReader CANNOT PUT a vault key (403 Forbidden)
    let tmp_provider = PassphraseKeyProvider::with_config(passphrase, Argon2Config::fast_for_tests())
        .unwrap();
    let canonical_scope = mode_b_org_key_scope(org.as_str());
    let _ = huma_core::traits::KeyProvider::active_dek(&tmp_provider, &canonical_scope)
        .await
        .unwrap();
    let tmp_meta = tmp_provider.export_key_metas().pop().unwrap();
    let reader_put_err = bootstrap_b
        .put_or_get_vault_key(Some(project_id.as_str()), &init_get.scope_key, &tmp_meta)
        .await
        .unwrap_err();
    assert!(
        reader_put_err.is_forbidden(),
        "ProjectReader MUST get 403 on PUT /v2/vault/key, got: {reader_put_err}"
    );

    // 1. Device A (remote name "corp-a") initializes & atomically registers wrapped VaultKeyMeta
    let tmp_a = tempfile::tempdir().unwrap();
    let db_a = V2Database::open(tmp_a.path().join("index.db")).unwrap();
    let cas_a = LocalCasStore::open(tmp_a.path()).unwrap();
    let clock_a = Arc::new(HlcClock::for_device("mac-a"));

    let (cipher_a, meta_a) = resolve_mode_b_passphrase_cipher(
        &bootstrap_a,
        passphrase,
        Some(project_id.as_str()),
        Some(&db_a),
        Some(Argon2Config::fast_for_tests()),
    )
    .await
    .unwrap();
    assert_eq!(meta_a.scope, canonical_scope);
    assert_eq!(meta_a.enc_tier, EncTier::E2eePassphrase);
    assert!(meta_a.kek_ref.starts_with("argon2id:"));
    assert!(!meta_a.kek_ref.contains(passphrase));
    assert!(!meta_a.wrapped_dek_b64.contains(passphrase));

    // Concurrent/second PUT with a different random salt+DEK MUST NOT clobber meta_a!
    let race_put = bootstrap_a
        .put_or_get_vault_key(Some(project_id.as_str()), &init_get.scope_key, &tmp_meta)
        .await
        .unwrap();
    assert!(!race_put.created, "second writer must hit ON CONFLICT DO NOTHING");
    assert_eq!(
        race_put.vault_key, meta_a,
        "first-writer-wins MUST return Device A's canonical VaultKeyMeta without clobbering!"
    );

    let catalog_a = Arc::new(
        ModeBServerCatalog::new(
            ModeBConfig::new(&h.server_url, "tok-zk-dev-a", project_id.as_str(), "mac-a")
                .with_hydration_mode(HydrationMode::OnDemand)
                .with_cipher_mode(cipher_a)
                .with_timeout_secs(15),
        )
        .unwrap(),
    );
    let engine_a =
        ModeBSyncEngine::with_remote_name(Arc::clone(&catalog_a), "corp-a").with_clock(clock_a.clone());

    // Device A ingests a session with turns + multi-chunk 1.25 MiB native mirror and pushes!
    let zk_secret = "TWO_DEVICE_E2EE_PASSPHRASE_SECRET_PAYLOAD_7741";
    let mirror_bytes = deterministic_pseudo_random_bytes(1280 * 1024, 0xFACE_B00C_9988_7766);
    let ingest_a = ingest_exported_session(
        &IngestRequest {
            org_id: org.clone(),
            device_id: "mac-a".to_string(),
            harness: HarnessId::ClaudeCode,
            conversation_id: Some("conv-zk-2dev-01".to_string()),
            title: "Two-Device Zero-Knowledge Passphrase Session".to_string(),
            project_identity_override: Some(make_project_identity(
                project_id.as_str(),
                "zk-two-device-repo",
            )),
            created_at: "2026-12-03T13:30:00Z".to_string(),
            updated_at: "2026-12-03T13:31:00Z".to_string(),
            turns: vec![make_turn(
                0,
                TurnRole::User,
                format!("Verify 2-device decrypt for {zk_secret}."),
                "2026-12-03T13:30:15Z",
            )],
            artifacts: vec![IngestArtifact {
                relative_path: "native/zk-state.db".to_string(),
                artifact_kind: ArtifactKind::NativeMirror,
                bytes: mirror_bytes.clone(),
                mime_type: Some("application/x-sqlite3".to_string()),
            }],
            snapshot_kind: SnapshotKind::HeadLatest,
            ..Default::default()
        },
        &db_a,
        &cas_a,
        &clock_a,
        &dlp,
        &policy,
    )
    .unwrap();

    let push_a = engine_a
        .push_pending(&db_a, &cas_a, project_id.as_str())
        .await
        .unwrap();
    assert!(push_a.pushed_events >= 3);
    assert!(push_a.uploaded_objects >= 3);

    // Every object in S3 MUST be HUMAENC2 ciphertext with zero plaintext leakage!
    let stored = h.s3.snapshot_objects();
    assert!(stored.len() >= 3);
    for (k, bytes) in &stored {
        assert!(has_humaenc2_magic(bytes), "S3 blob '{k}' must be HUMAENC2 encrypted");
        assert!(!String::from_utf8_lossy(bytes).contains(zk_secret));
    }

    // Zero-Knowledge server search returns 0 hits
    let srv_search = bootstrap_b
        .search_server(zk_secret, Some(project_id.as_str()), Some(10))
        .await
        .unwrap();
    assert!(srv_search.turns.is_empty() && srv_search.sessions.is_empty());

    // 2. Brand-new Device B (remote name "corp-b", completely empty DB & CAS, ProjectReader ONLY,
    //    sharing ONLY the passphrase!) fetches canonical VaultKeyMeta and unlocks!
    let tmp_b = tempfile::tempdir().unwrap();
    let db_b = V2Database::open(tmp_b.path().join("index.db")).unwrap();
    let cas_b = LocalCasStore::open(tmp_b.path()).unwrap();
    let clock_b = Arc::new(HlcClock::for_device("linux-b"));
    assert!(db_b.list_vault_keys().unwrap().is_empty());

    let (cipher_b, meta_b) = resolve_mode_b_passphrase_cipher(
        &bootstrap_b,
        passphrase,
        Some(project_id.as_str()),
        Some(&db_b),
        None,
    )
    .await
    .unwrap();
    assert_eq!(meta_b, meta_a, "Device B must converge on Device A's canonical VaultKeyMeta");
    assert_eq!(db_b.list_vault_keys().unwrap(), vec![meta_a.clone()]);

    let catalog_b = Arc::new(
        ModeBServerCatalog::new(
            ModeBConfig::new(&h.server_url, "tok-zk-dev-b", project_id.as_str(), "linux-b")
                .with_hydration_mode(HydrationMode::OnDemand)
                .with_cipher_mode(cipher_b)
                .with_timeout_secs(15),
        )
        .unwrap(),
    );
    let engine_b =
        ModeBSyncEngine::with_remote_name(Arc::clone(&catalog_b), "corp-b").with_clock(clock_b);

    // Device B pulls & decrypts .hpack turns cleanly
    let pull_b = engine_b
        .pull_remote(&db_b, &cas_b, project_id.as_str())
        .await
        .unwrap();
    assert_eq!(pull_b.pulled_events, push_a.pushed_events);
    assert_eq!(pull_b.packs_downloaded, 1);
    assert_eq!(pull_b.turns_indexed, 1);
    let local_hits = db_b.search_sessions_and_turns(zk_secret, 10).unwrap();
    assert_eq!(local_hits.turns.len(), 1);

    // Device B hydrates & decrypts all multi-chunk HUMAENC2 .hchk blobs bit-for-bit!
    let hyd_b = engine_b
        .hydrate_head(&db_b, &cas_b, ingest_a.session_id, &ingest_a.head_id)
        .await
        .unwrap();
    assert!(hyd_b.chunks_fetched >= 2);
    assert!(hyd_b.native_mirror_hydrated);
    let mat_b = hydrate_head_snapshot(&db_b, &cas_b, ingest_a.session_id, &ingest_a.head_id)
        .unwrap();
    assert_eq!(mat_b.artifacts.len(), 1);
    assert_eq!(
        mat_b.artifacts[0].bytes, mirror_bytes,
        "Device B decrypted native mirror MUST match Device A's original bytes bit-for-bit!"
    );

    // 3. Wrong passphrase on Device C MUST fail immediately with Auth error
    let wrong_err = resolve_mode_b_passphrase_cipher(
        &bootstrap_b,
        "completely-wrong-passphrase",
        Some(project_id.as_str()),
        None,
        None,
    )
    .await
    .unwrap_err();
    assert!(
        matches!(wrong_err, huma_storage::StorageError::Auth(_)),
        "wrong passphrase MUST fail with StorageError::Auth, got: {wrong_err}"
    );

    // 4. Offline fallback: Device B with unreachable server still unlocks from local SQLite `vault_keys`
    let offline_catalog = ModeBServerCatalog::new(
        ModeBConfig::new("http://127.0.0.1:1", "tok-zk-dev-b", project_id.as_str(), "linux-b")
            .with_org_id(org.as_str())
            .with_timeout_secs(1),
    )
    .unwrap();
    let (_offline_cipher, offline_meta) = resolve_mode_b_passphrase_cipher(
        &offline_catalog,
        passphrase,
        Some(project_id.as_str()),
        Some(&db_b),
        None,
    )
    .await
    .unwrap();
    assert_eq!(offline_meta, meta_a);
}
