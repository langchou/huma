//! Phase 4 Enterprise Sync Catalog Server (`crates/huma-server`) Acceptance & Load Test Suite.
//!
//! Spins up real `axum` HTTP/SSE servers bound to `127.0.0.1:0` backed by file-based SQLite WAL
//! [`SqliteCatalogStore`] instances and exercises:
//! 1. Health check (`VerifyReport` with `kind: "huma-server"`).
//! 2. 1,000-concurrent-write stress test across multiple devices/projects/heads verifying
//!    1,000/1,000 success, gapless strictly monotonic `server_seq` (`1..=1000`), unbroken
//!    SHA-256 audit chain, and P99 latency `< 100ms`.
//! 3. Multi-tenant & per-project RBAC isolation on every endpoint.
//! 4. Enterprise KMS DEK rotation, immediate offboarding revocation, KEK crypto-shredding,
//!    and verifiable SHA-256 audit chain (`verify_audit_chain`).
//! 5. Batch AWS SigV4 presigned URL minting & enterprise instant object deduplication.
//! 6. Real-time SSE live push stream with strict RBAC filtering.
//! 7. Zero-knowledge E2EE privacy guard (strict exclusion from server-side search & KMS)
//!    plus Enterprise JSONL trajectory export linking PR↔Session provenance.

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use futures_util::StreamExt;
use huma_core::crypto::{
    decrypt_humaenc2_with_key, encrypt_humaenc2, parse_humaenc2_header, ActiveDek,
};
use huma_core::hash::sha256_bytes;
use huma_core::hlc::Hlc;
use huma_core::ids::{ContentHash, HarnessId, HeadId, OrgId, ProjectId, SessionId};
use huma_core::model::{
    EncTier, HwalEvent, HwalEventPayload, KeyScope, ProjectKind, SessionVisibility, TagOp,
    TurnRole, VaultKeyMeta, VaultKeyStatus,
};
use huma_server::{
    build_router, verify_audit_chain, AdminProjectRequest, AdminRbacGrantRequest, AuditLogResponse,
    KmsRevokeRequest, KmsRevokeResponse, KmsRotateRequest, KmsRotateResponse, KmsUnwrapRequest,
    KmsUnwrapResponse, ObjectKind, PresignDirection, PresignObjectItem, PresignRequest,
    PresignResponse, PresignSigner, PushRequest, Role, S3PresignConfig, SearchResponse,
    SearchableTurnInput, ServerState, SqliteCatalogStore, SseChangeEvent, TrajectoryRecord,
    VaultKeyGetResponse, VaultKeyPutRequest, VaultKeyPutResponse, ALL_PROJECTS_WILDCARD,
};
use huma_storage::{PullBatch, PushAck, RemoteKind, VerifyReport};
use reqwest::StatusCode;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio::net::TcpSocket;
use uuid::Uuid;

struct TestHarness {
    base_url: String,
    state: ServerState,
    client: reqwest::Client,
    _tempdir: TempDir,
    _server_handle: tokio::task::JoinHandle<()>,
}

impl TestHarness {
    async fn start() -> Self {
        let tempdir = tempfile::tempdir().expect("create tempdir");
        let db_path = tempdir.path().join("catalog.db");
        let store = Arc::new(
            SqliteCatalogStore::open(&db_path, 8, 128).expect("open SqliteCatalogStore"),
        );

        let presigner = PresignSigner::new(S3PresignConfig {
            bucket: "huma-enterprise-test".to_string(),
            region: "us-east-1".to_string(),
            endpoint: Some("https://s3.us-east-1.amazonaws.com".to_string()),
            prefix: "enterprise".to_string(),
            path_style: false,
            access_key_id: "AKIAIOSFODNN7EXAMPLE".to_string(),
            secret_access_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".to_string(),
            session_token: None,
            default_ttl_secs: 900,
        })
        .expect("build PresignSigner");

        let state = ServerState::new(store, presigner, "enterprise".to_string(), 4096);
        let router = build_router(state.clone());

        // Use explicit listen backlog (2048) to handle 1,000+ simultaneous loopback handshakes cleanly.
        let socket = TcpSocket::new_v4().expect("create tcp socket");
        socket.set_reuseaddr(true).expect("set reuseaddr");
        socket
            .bind("127.0.0.1:0".parse::<SocketAddr>().unwrap())
            .expect("bind 127.0.0.1:0");
        let listener = socket.listen(2048).expect("listen");
        let addr = listener.local_addr().expect("local_addr");

        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let client = reqwest::Client::builder()
            .no_proxy()
            .pool_max_idle_per_host(128)
            .tcp_nodelay(true)
            .timeout(Duration::from_secs(30))
            .build()
            .expect("build reqwest client");

        Self {
            base_url: format!("http://{addr}"),
            state,
            client,
            _tempdir: tempdir,
            _server_handle: server_handle,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }
}

fn make_head_advance_event(
    project_id: &ProjectId,
    session_id: SessionId,
    device_id: &str,
    branch: &str,
    hlc_ms: u64,
    hlc_logical: u16,
    seed: &[u8],
) -> HwalEvent {
    let node = Hlc::node_id_from_device(device_id);
    let hlc = Hlc::new(hlc_ms, hlc_logical, node).unwrap();
    let head_id = HeadId::new(device_id, HarnessId::ClaudeCode, branch);
    let snap = ContentHash::from_bytes(sha256_bytes(&[seed, b":snap"].concat()));
    let turn = ContentHash::from_bytes(sha256_bytes(&[seed, b":turn"].concat()));
    let pack = ContentHash::from_bytes(sha256_bytes(&[seed, b":pack"].concat()));
    let chunk = ContentHash::from_bytes(sha256_bytes(&[seed, b":chunk"].concat()));

    HwalEvent {
        event_id: Uuid::now_v7(),
        hlc,
        payload: HwalEventPayload::HeadAdvance {
            project_id: project_id.clone(),
            session_id,
            head_id,
            harness: HarnessId::ClaudeCode,
            source_conversation_id: Some(format!("conv-{device_id}-{branch}")),
            snapshot_hash: snap,
            tip_turn_hash: Some(turn),
            pack_hash: pack,
            required_chunks: vec![chunk],
            turn_blob_chunks: Vec::new(),
            forked_from: None,
        },
    }
}

fn make_session_upsert_event(
    project_id: &ProjectId,
    session_id: SessionId,
    title: &str,
    slug: &str,
    device_id: &str,
    hlc_ms: u64,
) -> HwalEvent {
    let node = Hlc::node_id_from_device(device_id);
    let hlc = Hlc::new(hlc_ms, 0, node).unwrap();
    HwalEvent {
        event_id: Uuid::now_v7(),
        hlc,
        payload: HwalEventPayload::SessionUpsert {
            project_id: project_id.clone(),
            session_id,
            display_slug: slug.to_string(),
            title: title.to_string(),
            origin_harness: HarnessId::ClaudeCode,
            origin_conversation_id: Some(format!("conv-{slug}")),
            origin_device_id: device_id.to_string(),
            visibility: SessionVisibility::Project,
            archived: false,
            created_at: "2026-12-03T12:00:00Z".to_string(),
        },
    }
}

// ---------------------------------------------------------------------------
// 1. Health Probe
// ---------------------------------------------------------------------------

#[tokio::test]
async fn health_endpoint_returns_huma_server_verify_report() {
    let h = TestHarness::start().await;

    let resp = h.client.get(h.url("/v2/health")).send().await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let report: VerifyReport = resp.json().await.unwrap();
    assert!(report.ok);
    assert_eq!(report.kind, RemoteKind::HumaServer);
    assert!(report.supports_conditional_put);
    assert!(report.details.unwrap_or_default().contains("driver=sqlite"));
}

// ---------------------------------------------------------------------------
// 2. 1,000-Concurrent-Write Stress Test (Monotonic Seq + P99 < 100ms)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn stress_1000_concurrent_writes_zero_gaps_and_p99_under_100ms() {
    const TOTAL_WRITES: usize = 1_000;
    let h = TestHarness::start().await;
    let org = OrgId::new("stress-org").unwrap();
    let token = "tok-stress-writer";

    h.state
        .seed_principal(
            token,
            "stress-admin",
            org.clone(),
            vec![Role::OrgAdmin],
            vec![(ALL_PROJECTS_WILDCARD.to_string(), Role::OrgAdmin)],
        )
        .await
        .unwrap();

    // Simulate 20 concurrent enterprise devices speaking HTTP/2 (multiplexed streams over h2c)
    // releasing all 1,000 HTTP POST /v2/sync/push requests at the exact same instant via Barrier,
    // avoiding macOS's default kern.ipc.somaxconn=128 fresh-SYN cap while truly hitting the server
    // with 1,000 simultaneous in-flight requests!
    let device_clients: Vec<reqwest::Client> = (0..20)
        .map(|_| {
            reqwest::Client::builder()
                .no_proxy()
                .http2_prior_knowledge()
                .tcp_nodelay(true)
                .timeout(Duration::from_secs(30))
                .build()
                .expect("build device HTTP/2 client")
        })
        .collect();

    // Warm up each device's TCP/HTTP2 connection with GET /v2/health (does not advance sync_seq).
    for c in &device_clients {
        let warm = c.get(h.url("/v2/health")).send().await.unwrap();
        assert_eq!(warm.status(), StatusCode::OK);
    }

    let projects: Vec<ProjectId> = (0..10)
        .map(|i| ProjectId::new(format!("git-{i:016x}")).unwrap())
        .collect();
    let sessions: Vec<SessionId> = (0..25).map(|_| SessionId::new_random_v7()).collect();

    let barrier = Arc::new(tokio::sync::Barrier::new(TOTAL_WRITES));
    let start_all = Instant::now();
    let mut handles = Vec::with_capacity(TOTAL_WRITES);

    for i in 0..TOTAL_WRITES {
        let client = device_clients[i % device_clients.len()].clone();
        let url = h.url("/v2/sync/push");
        let auth_hdr = format!("Bearer {token}");
        let proj = projects[i % projects.len()].clone();
        let sess = sessions[i % sessions.len()];
        let device = format!("dev-{:02}", i % 20);
        let branch = format!("head-{}", i % 50);
        let b = Arc::clone(&barrier);

        handles.push(tokio::spawn(async move {
            let ev = make_head_advance_event(
                &proj,
                sess,
                &device,
                &branch,
                1_765_000_000_000 + (i as u64),
                (i % 100) as u16,
                format!("stress-item-{i}").as_bytes(),
            );
            let req_body = PushRequest {
                writer_device_id: device,
                project_id: Some(proj),
                events: vec![ev],
                objects: Vec::new(),
                enc_tier: Some(EncTier::EnterpriseKms),
                searchable_turns: Vec::new(),
            };

            // Release all 1,000 tasks concurrently!
            b.wait().await;
            let t0 = Instant::now();
            let resp = client
                .post(&url)
                .header("Authorization", auth_hdr)
                .json(&req_body)
                .send()
                .await
                .expect("HTTP push request failed");
            let status = resp.status();
            let raw_body = resp.text().await.expect("read push response body");
            let elapsed = t0.elapsed();
            assert_eq!(
                status,
                StatusCode::OK,
                "push {i} failed with HTTP {status}: {raw_body}"
            );
            let ack: PushAck = serde_json::from_str(&raw_body)
                .unwrap_or_else(|e| panic!("decode PushAck ({status}): {e}; body={raw_body}"));
            (status, ack, elapsed)
        }));
    }

    let mut seqs = Vec::with_capacity(TOTAL_WRITES);
    let mut latencies_us: Vec<u128> = Vec::with_capacity(TOTAL_WRITES);

    for handle in handles {
        let (status, ack, elapsed) = handle.await.expect("join stress task");
        assert_eq!(status, StatusCode::OK, "expected 200 OK on concurrent push");
        assert_eq!(ack.accepted_event_ids.len(), 1);
        let seq = ack.server_seq.expect("PushAck must include server_seq");
        assert_eq!(ack.cursor_value, seq.to_string());
        seqs.push(seq);
        latencies_us.push(elapsed.as_micros());
    }

    let total_elapsed = start_all.elapsed();
    seqs.sort_unstable();
    latencies_us.sort_unstable();

    // Verify 1,000 / 1,000 strictly monotonic gapless server_seq (1..=1000) with 0 gaps & 0 dupes!
    assert_eq!(seqs.len(), TOTAL_WRITES);
    let expected: Vec<u64> = (1..=(TOTAL_WRITES as u64)).collect();
    assert_eq!(seqs, expected, "server_seq must be strictly 1..=1000 with 0 gaps/dupes");

    let p50_ms = (latencies_us[TOTAL_WRITES * 50 / 100] as f64) / 1000.0;
    let p95_ms = (latencies_us[TOTAL_WRITES * 95 / 100] as f64) / 1000.0;
    let p99_ms = (latencies_us[TOTAL_WRITES * 99 / 100] as f64) / 1000.0;
    let max_ms = (*latencies_us.last().unwrap() as f64) / 1000.0;
    let rps = (TOTAL_WRITES as f64) / total_elapsed.as_secs_f64();

    println!(
        "[huma-server stress] 1000 concurrent writes completed in {:.2}ms ({:.0} req/s) | P50={:.2}ms P95={:.2}ms P99={:.2}ms Max={:.2}ms",
        total_elapsed.as_secs_f64() * 1000.0,
        rps,
        p50_ms,
        p95_ms,
        p99_ms,
        max_ms
    );

    // Verify release target P99 < 100ms (and generous bound in debug builds)
    if cfg!(not(debug_assertions)) {
        assert!(
            p99_ms < 100.0,
            "Release P99 latency {p99_ms:.2}ms exceeded 100ms SLA!"
        );
    } else {
        assert!(
            p99_ms < 5_000.0,
            "Debug P99 latency {p99_ms:.2}ms exceeded 5,000ms sanity threshold!"
        );
    }

    // Verify incremental pull retrieves all 1,000 events across paginated cursor fetches
    let mut cursor = 0u64;
    let mut pulled_total = 0usize;
    loop {
        let resp = h
            .client
            .get(h.url(&format!("/v2/sync/pull?cursor={cursor}&limit=250")))
            .header("Authorization", format!("Bearer {token}"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let batch: PullBatch = resp.json().await.unwrap();
        pulled_total += batch.events.len();
        let next_cursor = batch
            .updated_cursors
            .server_project_cursors
            .values()
            .filter_map(|v| v.parse::<u64>().ok())
            .max()
            .unwrap_or(cursor);
        cursor = cursor.max(next_cursor);
        if !batch.has_more {
            break;
        }
    }
    assert_eq!(pulled_total, TOTAL_WRITES);
    assert_eq!(cursor, TOTAL_WRITES as u64);

    // Verify immutable SHA-256 hash-chained audit trail across all 1,000 commits!
    let audit_resp = h
        .client
        .get(h.url("/v2/admin/audit?limit=2000"))
        .header("Authorization", format!("Bearer {token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(audit_resp.status(), StatusCode::OK);
    let audit: AuditLogResponse = audit_resp.json().await.unwrap();
    assert_eq!(audit.entries.len(), TOTAL_WRITES);
    assert!(audit.verification.valid, "audit chain invalid: {:?}", audit.verification);
    let local_verify = verify_audit_chain(&audit.entries);
    assert!(local_verify.valid);
}

// ---------------------------------------------------------------------------
// 3. Multi-Tenant & Role RBAC Isolation Test
// ---------------------------------------------------------------------------

#[tokio::test]
async fn rbac_enforces_tenant_and_role_isolation_on_every_endpoint() {
    let h = TestHarness::start().await;

    let org_a = OrgId::new("tenant-alpha").unwrap();
    let org_b = OrgId::new("tenant-beta").unwrap();
    let proj_a1 = ProjectId::new("git-aaaa000000000001").unwrap();
    let proj_a2 = ProjectId::new("git-aaaa000000000002").unwrap();
    let proj_b1 = ProjectId::new("git-bbbb000000000001").unwrap();

    // Seed Org A admin & Org B admin
    h.state
        .seed_principal(
            "tok-admin-a",
            "admin-a",
            org_a.clone(),
            vec![Role::OrgAdmin],
            vec![(ALL_PROJECTS_WILDCARD.to_string(), Role::OrgAdmin)],
        )
        .await
        .unwrap();
    h.state
        .seed_principal(
            "tok-admin-b",
            "admin-b",
            org_b.clone(),
            vec![Role::OrgAdmin],
            vec![(ALL_PROJECTS_WILDCARD.to_string(), Role::OrgAdmin)],
        )
        .await
        .unwrap();

    // Provision writer-a, reader-a (both scoped ONLY to proj_a1), and auditor-a via /v2/admin/rbac/grants
    for grant_req in [
        AdminRbacGrantRequest {
            actor_id: "writer-a".to_string(),
            bearer_token: Some("tok-writer-a".to_string()),
            org_roles: Some(vec![Role::ProjectWriter]),
            project_id: Some(proj_a1.to_string()),
            role: Some(Role::ProjectWriter),
            revoke: false,
            revoke_token: false,
        },
        AdminRbacGrantRequest {
            actor_id: "reader-a".to_string(),
            bearer_token: Some("tok-reader-a".to_string()),
            org_roles: Some(vec![Role::ProjectReader]),
            project_id: Some(proj_a1.to_string()),
            role: Some(Role::ProjectReader),
            revoke: false,
            revoke_token: false,
        },
        AdminRbacGrantRequest {
            actor_id: "auditor-a".to_string(),
            bearer_token: Some("tok-auditor-a".to_string()),
            org_roles: Some(vec![Role::Auditor]),
            project_id: None,
            role: None,
            revoke: false,
            revoke_token: false,
        },
    ] {
        let r = h
            .client
            .post(h.url("/v2/admin/rbac/grants"))
            .header("Authorization", "Bearer tok-admin-a")
            .json(&grant_req)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
    }

    // 1. Missing token -> 401 Unauthorized
    let no_auth = h.client.get(h.url("/v2/sync/pull")).send().await.unwrap();
    assert_eq!(no_auth.status(), StatusCode::UNAUTHORIZED);

    // 2. writer-a CAN push to proj_a1, CANNOT push to proj_a2
    let sess_a1 = SessionId::new_random_v7();
    let push_a1 = PushRequest {
        writer_device_id: "mac-a".to_string(),
        project_id: Some(proj_a1.clone()),
        events: vec![
            make_session_upsert_event(
                &proj_a1,
                sess_a1,
                "Alpha Secret Roadmap",
                "alpha-roadmap",
                "mac-a",
                1_765_000_000_100,
            ),
            make_head_advance_event(
                &proj_a1,
                sess_a1,
                "mac-a",
                "main",
                1_765_000_000_101,
                0,
                b"a1-seed",
            ),
        ],
        objects: Vec::new(),
        enc_tier: Some(EncTier::EnterpriseKms),
        searchable_turns: Vec::new(),
    };
    let r = h
        .client
        .post(h.url("/v2/sync/push"))
        .header("Authorization", "Bearer tok-writer-a")
        .json(&push_a1)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);

    let push_a2 = PushRequest {
        writer_device_id: "mac-a".to_string(),
        project_id: Some(proj_a2.clone()),
        events: vec![make_head_advance_event(
            &proj_a2,
            SessionId::new_random_v7(),
            "mac-a",
            "main",
            1_765_000_000_102,
            0,
            b"a2-seed",
        )],
        objects: Vec::new(),
        enc_tier: Some(EncTier::EnterpriseKms),
        searchable_turns: Vec::new(),
    };
    let r = h
        .client
        .post(h.url("/v2/sync/push"))
        .header("Authorization", "Bearer tok-writer-a")
        .json(&push_a2)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);

    // 3. reader-a CANNOT push, CANNOT presign PUT, CANNOT call admin endpoints, CAN pull/search proj_a1
    let r = h
        .client
        .post(h.url("/v2/sync/push"))
        .header("Authorization", "Bearer tok-reader-a")
        .json(&push_a1)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);

    let presign_put = PresignRequest {
        org_id: Some(org_a.clone()),
        project_id: proj_a1.clone(),
        direction: PresignDirection::Put,
        objects: vec![PresignObjectItem {
            kind: ObjectKind::Chunk,
            hash: ContentHash::from_bytes(sha256_bytes(b"reader-put-attempt")),
            size_bytes: Some(128),
        }],
        expires_in_secs: Some(900),
    };
    let r = h
        .client
        .post(h.url("/v2/objects/presign"))
        .header("Authorization", "Bearer tok-reader-a")
        .json(&presign_put)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);

    let r = h
        .client
        .get(h.url(&format!("/v2/sync/pull?projectId={proj_a1}")))
        .header("Authorization", "Bearer tok-reader-a")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let pulled: PullBatch = r.json().await.unwrap();
    assert_eq!(pulled.events.len(), 2);

    // reader-a CANNOT pull or search proj_a2
    let r = h
        .client
        .get(h.url(&format!("/v2/sync/pull?projectId={proj_a2}")))
        .header("Authorization", "Bearer tok-reader-a")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);

    // 4. writer-a CANNOT call Admin endpoints (/v2/admin/audit, /v2/admin/rbac/grants, /v2/admin/kms/rotate)
    for (method, path, body) in [
        ("GET", "/v2/admin/audit", None),
        (
            "POST",
            "/v2/admin/kms/rotate",
            Some(serde_json::json!({ "projectId": proj_a1.as_str() })),
        ),
        (
            "POST",
            "/v2/admin/rbac/grants",
            Some(serde_json::json!({ "actorId": "evil", "projectId": "*", "role": "org_admin" })),
        ),
    ] {
        let req = if method == "GET" {
            h.client.get(h.url(path))
        } else {
            h.client.post(h.url(path)).json(&body.unwrap())
        };
        let r = req
            .header("Authorization", "Bearer tok-writer-a")
            .send()
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            StatusCode::FORBIDDEN,
            "writer-a must get 403 on {method} {path}"
        );
    }

    // 5. auditor-a CAN read /v2/admin/audit, CANNOT push or mutate RBAC
    let r = h
        .client
        .get(h.url("/v2/admin/audit"))
        .header("Authorization", "Bearer tok-auditor-a")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);

    let r = h
        .client
        .post(h.url("/v2/sync/push"))
        .header("Authorization", "Bearer tok-auditor-a")
        .json(&push_a1)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);

    // 6. Strict cross-tenant isolation: Tenant B (admin-b) CANNOT pull, search, or presign Tenant A!
    let r = h
        .client
        .post(h.url("/v2/objects/presign"))
        .header("Authorization", "Bearer tok-admin-b")
        .json(&PresignRequest {
            org_id: Some(org_a.clone()),
            project_id: proj_a1.clone(),
            direction: PresignDirection::Get,
            objects: vec![PresignObjectItem {
                kind: ObjectKind::Pack,
                hash: ContentHash::from_bytes(sha256_bytes(b"a1-seed:pack")),
                size_bytes: None,
            }],
            expires_in_secs: None,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);

    let r = h
        .client
        .get(h.url("/v2/sync/pull"))
        .header("Authorization", "Bearer tok-admin-b")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let beta_pull: PullBatch = r.json().await.unwrap();
    assert!(
        beta_pull.events.is_empty(),
        "Tenant B must see zero events from Tenant A!"
    );

    let r = h
        .client
        .get(h.url("/v2/search?q=Roadmap"))
        .header("Authorization", "Bearer tok-admin-b")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let beta_search: SearchResponse = r.json().await.unwrap();
    assert!(beta_search.sessions.is_empty() && beta_search.turns.is_empty());

    // Push in Tenant B stays isolated from Tenant A
    let push_b1 = PushRequest {
        writer_device_id: "mac-b".to_string(),
        project_id: Some(proj_b1.clone()),
        events: vec![make_session_upsert_event(
            &proj_b1,
            SessionId::new_random_v7(),
            "Beta Confidential Plan",
            "beta-plan",
            "mac-b",
            1_765_000_000_200,
        )],
        objects: Vec::new(),
        enc_tier: Some(EncTier::EnterpriseKms),
        searchable_turns: Vec::new(),
    };
    let r = h
        .client
        .post(h.url("/v2/sync/push"))
        .header("Authorization", "Bearer tok-admin-b")
        .json(&push_b1)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);

    let r = h
        .client
        .get(h.url("/v2/search?q=Confidential"))
        .header("Authorization", "Bearer tok-admin-a")
        .send()
        .await
        .unwrap();
    let alpha_search: SearchResponse = r.json().await.unwrap();
    assert!(
        alpha_search.sessions.is_empty(),
        "Tenant A must see zero search hits from Tenant B!"
    );
}

// ---------------------------------------------------------------------------
// 4. KMS Rotation, Offboarding Revocation & Crypto-Shredding Test
// ---------------------------------------------------------------------------

#[tokio::test]
async fn kms_offboarding_revocation_and_crypto_shredding_with_verified_audit_chain() {
    let h = TestHarness::start().await;
    let org = OrgId::new("acme-kms").unwrap();
    let proj = ProjectId::new("git-kms0000000000001").unwrap();

    h.state
        .seed_principal(
            "tok-kms-admin",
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
            "alice-departing",
            org.clone(),
            vec![Role::ProjectWriter],
            vec![(proj.to_string(), Role::ProjectWriter)],
        )
        .await
        .unwrap();
    h.state
        .seed_principal(
            "tok-bob",
            "bob-active",
            org.clone(),
            vec![Role::ProjectReader],
            vec![(proj.to_string(), Role::ProjectReader)],
        )
        .await
        .unwrap();

    // 1. Provision v1 DEK, then rotate to v2
    let r1 = h
        .client
        .post(h.url("/v2/admin/kms/rotate"))
        .header("Authorization", "Bearer tok-kms-admin")
        .json(&KmsRotateRequest {
            project_id: Some(proj.clone()),
            scope: None,
            kek_ref: Some("kms://acme/prod-kek-1".to_string()),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::OK);
    let rot1: KmsRotateResponse = r1.json().await.unwrap();
    assert_eq!(rot1.version, 1);
    assert_eq!(rot1.key_meta.key_id, format!("proj:{proj}:v1"));
    assert!(rot1.previous_key_id.is_none());

    let r2 = h
        .client
        .post(h.url("/v2/admin/kms/rotate"))
        .header("Authorization", "Bearer tok-kms-admin")
        .json(&KmsRotateRequest {
            project_id: Some(proj.clone()),
            scope: None,
            kek_ref: Some("kms://acme/prod-kek-1".to_string()),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::OK);
    let rot2: KmsRotateResponse = r2.json().await.unwrap();
    assert_eq!(rot2.version, 2);
    assert_eq!(rot2.key_meta.key_id, format!("proj:{proj}:v2"));
    assert_eq!(rot2.previous_key_id.as_deref(), Some(rot1.key_meta.key_id.as_str()));

    // 2. Employee Alice unwraps DEK v2 BEFORE revocation -> 200 OK & works with HUMAENC2!
    let unwrap_before = h
        .client
        .post(h.url("/v2/kms/unwrap"))
        .header("Authorization", "Bearer tok-alice")
        .json(&KmsUnwrapRequest {
            key_id: Some(rot2.key_meta.key_id.clone()),
            project_id: None,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(unwrap_before.status(), StatusCode::OK);
    let unwrapped: KmsUnwrapResponse = unwrap_before.json().await.unwrap();
    let dek_bytes = BASE64_STANDARD.decode(&unwrapped.dek_b64).unwrap();
    assert_eq!(dek_bytes.len(), 32);
    let mut dek = [0u8; 32];
    dek.copy_from_slice(&dek_bytes);

    let active_dek = ActiveDek {
        key_id: unwrapped.key_id.clone(),
        tier: EncTier::EnterpriseKms,
        key: dek,
    };
    let ciphertext = encrypt_humaenc2(b"enterprise secret turn payload", &active_dek, true).unwrap();
    let hdr = parse_humaenc2_header(&ciphertext).unwrap();
    let pt = decrypt_humaenc2_with_key(&ciphertext, &dek).unwrap();
    assert_eq!(hdr.key_id, rot2.key_meta.key_id);
    assert_eq!(pt, b"enterprise secret turn payload");

    // 3. Admin revokes Alice's KMS grant (employee offboarding)
    let revoke_alice = h
        .client
        .post(h.url("/v2/admin/kms/revoke"))
        .header("Authorization", "Bearer tok-kms-admin")
        .json(&KmsRevokeRequest {
            actor_id: Some("alice-departing".to_string()),
            key_id: None,
            kek_ref: None,
            reason: Some("employee offboarding".to_string()),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(revoke_alice.status(), StatusCode::OK);
    let rev_alice_body: KmsRevokeResponse = revoke_alice.json().await.unwrap();
    assert_eq!(rev_alice_body.revoked_actor_id.as_deref(), Some("alice-departing"));

    // 4. Alice IMMEDIATELY gets 403 Forbidden on unwrap!
    let alice_after = h
        .client
        .post(h.url("/v2/kms/unwrap"))
        .header("Authorization", "Bearer tok-alice")
        .json(&KmsUnwrapRequest {
            key_id: Some(rot2.key_meta.key_id.clone()),
            project_id: None,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(alice_after.status(), StatusCode::FORBIDDEN);

    // 5. Bob (active teammate) CAN still unwrap v2 before KEK crypto-shredding
    let bob_before = h
        .client
        .post(h.url("/v2/kms/unwrap"))
        .header("Authorization", "Bearer tok-bob")
        .json(&KmsUnwrapRequest {
            key_id: Some(rot2.key_meta.key_id.clone()),
            project_id: None,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(bob_before.status(), StatusCode::OK);

    // 6. Admin crypto-shreds the entire KEK (`kms://acme/prod-kek-1`)
    let shred = h
        .client
        .post(h.url("/v2/admin/kms/revoke"))
        .header("Authorization", "Bearer tok-kms-admin")
        .json(&KmsRevokeRequest {
            actor_id: None,
            key_id: None,
            kek_ref: Some("kms://acme/prod-kek-1".to_string()),
            reason: Some("GDPR crypto-shredding".to_string()),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(shred.status(), StatusCode::OK);
    let shred_body: KmsRevokeResponse = shred.json().await.unwrap();
    assert_eq!(
        shred_body.shredded_kek_ref.as_deref(),
        Some("kms://acme/prod-kek-1")
    );

    // 7. Bob and even Admin now receive immediate 403 Forbidden on unwrap!
    for tok in ["tok-bob", "tok-kms-admin"] {
        let res = h
            .client
            .post(h.url("/v2/kms/unwrap"))
            .header("Authorization", format!("Bearer {tok}"))
            .json(&KmsUnwrapRequest {
                key_id: Some(rot2.key_meta.key_id.clone()),
                project_id: None,
            })
            .send()
            .await
            .unwrap();
        assert_eq!(
            res.status(),
            StatusCode::FORBIDDEN,
            "shredded KEK must reject unwrap for {tok}"
        );
    }

    // 8. Verify complete SHA-256 hash-chained audit trail via verify_audit_chain()
    let audit_resp = h
        .client
        .get(h.url("/v2/admin/audit"))
        .header("Authorization", "Bearer tok-kms-admin")
        .send()
        .await
        .unwrap();
    assert_eq!(audit_resp.status(), StatusCode::OK);
    let audit: AuditLogResponse = audit_resp.json().await.unwrap();
    assert!(audit.verification.valid);
    let verified = verify_audit_chain(&audit.entries);
    assert!(verified.valid, "audit chain failed verification: {verified:?}");

    let actions: Vec<&str> = audit.entries.iter().map(|e| e.action.as_str()).collect();
    assert!(actions.contains(&"kms.rotate"));
    assert!(actions.contains(&"kms.unwrap"));
    assert!(actions.contains(&"kms.revoke_principal"));
    assert!(actions.contains(&"kms.unwrap_denied"));
    assert!(actions.contains(&"kms.shred_kek"));
}

// ---------------------------------------------------------------------------
// 5. Presigned URL Dedup Test
// ---------------------------------------------------------------------------

#[tokio::test]
async fn presign_mints_sigv4_urls_and_dedups_after_push_records_hashes() {
    let h = TestHarness::start().await;
    let org = OrgId::new("acme-presign").unwrap();
    let proj = ProjectId::new("git-pre0000000000001").unwrap();

    h.state
        .seed_principal(
            "tok-pre-writer",
            "dev-writer",
            org.clone(),
            vec![Role::ProjectWriter],
            vec![(proj.to_string(), Role::ProjectWriter)],
        )
        .await
        .unwrap();

    let ev = make_head_advance_event(
        &proj,
        SessionId::new_random_v7(),
        "laptop-1",
        "main",
        1_765_000_001_000,
        0,
        b"dedup-pack-1",
    );
    let (pack_hash, chunk_hash) = match &ev.payload {
        HwalEventPayload::HeadAdvance {
            pack_hash,
            required_chunks,
            ..
        } => (pack_hash.clone(), required_chunks[0].clone()),
        _ => unreachable!(),
    };

    // 1. First presign PUT -> neither object exists yet, both receive valid SigV4 PUT URLs!
    let pre1_resp = h
        .client
        .post(h.url("/v2/objects/presign"))
        .header("Authorization", "Bearer tok-pre-writer")
        .json(&PresignRequest {
            org_id: Some(org.clone()),
            project_id: proj.clone(),
            direction: PresignDirection::Put,
            objects: vec![
                PresignObjectItem {
                    kind: ObjectKind::Pack,
                    hash: pack_hash.clone(),
                    size_bytes: Some(4096),
                },
                PresignObjectItem {
                    kind: ObjectKind::Chunk,
                    hash: chunk_hash.clone(),
                    size_bytes: Some(262_144),
                },
            ],
            expires_in_secs: Some(900),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(pre1_resp.status(), StatusCode::OK);
    let pre1: PresignResponse = pre1_resp.json().await.unwrap();
    assert_eq!(pre1.deduped_count, 0);
    assert_eq!(pre1.items.len(), 2);
    for item in &pre1.items {
        assert!(!item.already_present);
        assert_eq!(item.method.as_deref(), Some("PUT"));
        let u = item.url.as_deref().expect("presigned PUT URL");
        assert!(u.contains("X-Amz-Algorithm=AWS4-HMAC-SHA256"));
        assert!(u.contains("X-Amz-Credential="));
        assert!(u.contains("X-Amz-Date="));
        assert!(u.contains("X-Amz-Expires=900"));
        assert!(u.contains("X-Amz-SignedHeaders=host"));
        assert!(u.contains("X-Amz-Signature="));
    }

    // 2. Push HeadAdvance event -> records pack_hash & chunk_hash in server_objects!
    let push_resp = h
        .client
        .post(h.url("/v2/sync/push"))
        .header("Authorization", "Bearer tok-pre-writer")
        .json(&PushRequest {
            writer_device_id: "laptop-1".to_string(),
            project_id: Some(proj.clone()),
            events: vec![ev],
            objects: Vec::new(),
            enc_tier: Some(EncTier::EnterpriseKms),
            searchable_turns: Vec::new(),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(push_resp.status(), StatusCode::OK);

    // 3. Second presign PUT with same 2 hashes + 1 new chunk -> 2 alreadyPresent=true (url=None), 1 new URL!
    let brand_new_chunk = ContentHash::from_bytes(sha256_bytes(b"brand-new-chunk-99"));
    let pre2_resp = h
        .client
        .post(h.url("/v2/objects/presign"))
        .header("Authorization", "Bearer tok-pre-writer")
        .json(&PresignRequest {
            org_id: Some(org.clone()),
            project_id: proj.clone(),
            direction: PresignDirection::Put,
            objects: vec![
                PresignObjectItem {
                    kind: ObjectKind::Pack,
                    hash: pack_hash.clone(),
                    size_bytes: Some(4096),
                },
                PresignObjectItem {
                    kind: ObjectKind::Chunk,
                    hash: chunk_hash.clone(),
                    size_bytes: Some(262_144),
                },
                PresignObjectItem {
                    kind: ObjectKind::Chunk,
                    hash: brand_new_chunk.clone(),
                    size_bytes: Some(128_000),
                },
            ],
            expires_in_secs: None,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(pre2_resp.status(), StatusCode::OK);
    let pre2: PresignResponse = pre2_resp.json().await.unwrap();
    assert_eq!(pre2.deduped_count, 2);
    assert!(pre2.items[0].already_present && pre2.items[0].url.is_none());
    assert!(pre2.items[1].already_present && pre2.items[1].url.is_none());
    assert!(!pre2.items[2].already_present && pre2.items[2].url.is_some());

    // 4. Presign GET returns valid SigV4 GET URLs with alreadyPresent=true
    let get_resp = h
        .client
        .post(h.url("/v2/objects/presign"))
        .header("Authorization", "Bearer tok-pre-writer")
        .json(&PresignRequest {
            org_id: Some(org),
            project_id: proj,
            direction: PresignDirection::Get,
            objects: vec![PresignObjectItem {
                kind: ObjectKind::Pack,
                hash: pack_hash,
                size_bytes: None,
            }],
            expires_in_secs: Some(300),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(get_resp.status(), StatusCode::OK);
    let get_pre: PresignResponse = get_resp.json().await.unwrap();
    assert!(get_pre.items[0].already_present);
    assert_eq!(get_pre.items[0].method.as_deref(), Some("GET"));
    assert!(get_pre.items[0]
        .url
        .as_deref()
        .unwrap()
        .contains("X-Amz-Expires=300"));
}

// ---------------------------------------------------------------------------
// 6. SSE Live Push & RBAC Isolation Test
// ---------------------------------------------------------------------------

#[tokio::test]
async fn sse_live_push_delivers_authorized_project_events_and_filters_unauthorized() {
    let h = TestHarness::start().await;
    let org = OrgId::new("acme-sse").unwrap();
    let proj_allowed = ProjectId::new("git-sse0000000000001").unwrap();
    let proj_secret = ProjectId::new("git-sse0000000000002").unwrap();

    h.state
        .seed_principal(
            "tok-sse-admin",
            "sse-admin",
            org.clone(),
            vec![Role::OrgAdmin],
            vec![(ALL_PROJECTS_WILDCARD.to_string(), Role::OrgAdmin)],
        )
        .await
        .unwrap();
    h.state
        .seed_principal(
            "tok-sse-reader",
            "sse-reader",
            org.clone(),
            vec![Role::ProjectReader],
            vec![(proj_allowed.to_string(), Role::ProjectReader)],
        )
        .await
        .unwrap();

    // Subscribing directly to an unauthorized projectId is rejected immediately with 403!
    let denied_sse = h
        .client
        .get(h.url(&format!("/v2/sync/stream?projectId={proj_secret}")))
        .header("Authorization", "Bearer tok-sse-reader")
        .send()
        .await
        .unwrap();
    assert_eq!(denied_sse.status(), StatusCode::FORBIDDEN);

    // Subscribe reader on unfiltered /v2/sync/stream (must only receive authorized proj_allowed!)
    let sse_resp = h
        .client
        .get(h.url("/v2/sync/stream"))
        .header("Authorization", "Bearer tok-sse-reader")
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), StatusCode::OK);
    let mut byte_stream = sse_resp.bytes_stream();

    // Read initial `: ready` SSE flush frame so subscription is guaranteed active before pushes.
    let first_chunk = tokio::time::timeout(Duration::from_secs(3), byte_stream.next())
        .await
        .expect("timed out waiting for SSE ready frame")
        .expect("stream ended")
        .expect("chunk error");
    assert!(String::from_utf8_lossy(&first_chunk).contains("ready"));

    // Push 1: to proj_secret (MUST NOT reach sse-reader!)
    let r_secret = h
        .client
        .post(h.url("/v2/sync/push"))
        .header("Authorization", "Bearer tok-sse-admin")
        .json(&PushRequest {
            writer_device_id: "admin-box".to_string(),
            project_id: Some(proj_secret.clone()),
            events: vec![make_head_advance_event(
                &proj_secret,
                SessionId::new_random_v7(),
                "admin-box",
                "secret",
                1_765_000_002_000,
                0,
                b"secret-sse",
            )],
            objects: Vec::new(),
            enc_tier: Some(EncTier::EnterpriseKms),
            searchable_turns: Vec::new(),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(r_secret.status(), StatusCode::OK);

    // Push 2: to proj_allowed (MUST arrive live at sse-reader!)
    let allowed_session = SessionId::new_random_v7();
    let r_allowed = h
        .client
        .post(h.url("/v2/sync/push"))
        .header("Authorization", "Bearer tok-sse-admin")
        .json(&PushRequest {
            writer_device_id: "admin-box".to_string(),
            project_id: Some(proj_allowed.clone()),
            events: vec![make_head_advance_event(
                &proj_allowed,
                allowed_session,
                "admin-box",
                "main",
                1_765_000_002_100,
                0,
                b"allowed-sse",
            )],
            objects: Vec::new(),
            enc_tier: Some(EncTier::EnterpriseKms),
            searchable_turns: Vec::new(),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(r_allowed.status(), StatusCode::OK);

    // Read SSE chunks until we parse the first `data:` line
    let mut buf = String::new();
    let received_event: SseChangeEvent = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let chunk = byte_stream
                .next()
                .await
                .expect("SSE stream closed early")
                .expect("SSE read error");
            buf.push_str(&String::from_utf8_lossy(&chunk));
            for line in buf.lines() {
                if let Some(json_part) = line.strip_prefix("data:") {
                    let trimmed = json_part.trim();
                    if !trimmed.is_empty() {
                        return serde_json::from_str::<SseChangeEvent>(trimmed)
                            .expect("valid SseChangeEvent JSON");
                    }
                }
            }
        }
    })
    .await
    .expect("timed out waiting for SSE event");

    // Must be the authorized event and NEVER the unauthorized secret project!
    assert_eq!(received_event.project_id, proj_allowed);
    assert_eq!(received_event.session_id, Some(allowed_session));
    assert_eq!(received_event.event_type, "head_advance");
    assert_eq!(received_event.server_seq, 2);
}

// ---------------------------------------------------------------------------
// 7. Zero-Knowledge E2EE Privacy Guard & Trajectory Export Provenance Test
// ---------------------------------------------------------------------------

#[tokio::test]
async fn zero_knowledge_e2ee_excluded_from_search_and_trajectory_export_links_pr_provenance() {
    let h = TestHarness::start().await;
    let org = OrgId::new("acme-zk").unwrap();
    let proj_kms = ProjectId::new("git-zk00000000000001").unwrap();
    let proj_e2ee = ProjectId::new("git-zk00000000000002").unwrap();

    h.state
        .seed_principal(
            "tok-zk-admin",
            "zk-admin",
            org.clone(),
            vec![Role::OrgAdmin],
            vec![(ALL_PROJECTS_WILDCARD.to_string(), Role::OrgAdmin)],
        )
        .await
        .unwrap();

    // Configure proj_kms as EnterpriseKms and proj_e2ee as Zero-Knowledge E2eeX25519
    for (pid, name, tier) in [
        (&proj_kms, "Enterprise Searchable Repo", EncTier::EnterpriseKms),
        (&proj_e2ee, "Zero-Knowledge Vault", EncTier::E2eeX25519),
    ] {
        let r = h
            .client
            .post(h.url("/v2/admin/projects"))
            .header("Authorization", "Bearer tok-zk-admin")
            .json(&AdminProjectRequest {
                project_id: pid.clone(),
                name: Some(name.to_string()),
                enc_tier: tier,
            })
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
    }

    // Attempting Enterprise KMS rotate on Zero-Knowledge E2EE project MUST fail with 403!
    let kms_on_e2ee = h
        .client
        .post(h.url("/v2/admin/kms/rotate"))
        .header("Authorization", "Bearer tok-zk-admin")
        .json(&KmsRotateRequest {
            project_id: Some(proj_e2ee.clone()),
            scope: None,
            kek_ref: None,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(kms_on_e2ee.status(), StatusCode::FORBIDDEN);

    let kms_sess = SessionId::new_random_v7();
    let e2ee_sess = SessionId::new_random_v7();
    let node = Hlc::node_id_from_device("dev-zk");
    let hlc_turn = Hlc::new(1_765_000_005_000, 1, node).unwrap();

    // Push identical canary keywords to BOTH proj_kms and proj_e2ee!
    let push_kms = PushRequest {
        writer_device_id: "dev-zk".to_string(),
        project_id: Some(proj_kms.clone()),
        events: vec![
            HwalEvent {
                event_id: Uuid::now_v7(),
                hlc: Hlc::new(1_765_000_004_900, 0, node).unwrap(),
                payload: HwalEventPayload::ProjectUpsert {
                    project_id: proj_kms.clone(),
                    org_id: org.clone(),
                    name: "Enterprise Payments".to_string(),
                    project_kind: ProjectKind::Git,
                    git_root_commit: Some("1111111111111111111111111111111111111111".to_string()),
                    git_remote_url: Some("github.com/acme/payments".to_string()),
                    harnesses: vec![HarnessId::ClaudeCode],
                    created_at: "2026-12-03T12:00:00Z".to_string(),
                },
            },
            make_session_upsert_event(
                &proj_kms,
                kms_sess,
                "QuantumZebraPayloads42 支付重构",
                "quantum-zebra-kms",
                "dev-zk",
                1_765_000_004_950,
            ),
            make_head_advance_event(
                &proj_kms,
                kms_sess,
                "dev-zk",
                "main",
                1_765_000_005_000,
                0,
                b"kms-traj-head",
            ),
        ],
        objects: Vec::new(),
        enc_tier: None,
        searchable_turns: vec![SearchableTurnInput {
            project_id: proj_kms.clone(),
            session_id: kms_sess,
            head_id: HeadId::new("dev-zk", HarnessId::ClaudeCode, "main"),
            turn_hash: ContentHash::from_bytes(sha256_bytes(b"kms-turn-1")),
            role: TurnRole::Assistant,
            source_harness: HarnessId::ClaudeCode,
            content_text: "Refactored QuantumZebraPayloads42 payment gateway with idempotency key."
                .to_string(),
            code_commit_sha: Some("abcdef1234567890abcdef1234567890abcdef12".to_string()),
            code_branch: Some("feat/payment-idempotency".to_string()),
            pr_url: Some("https://github.com/acme/payments/pull/428".to_string()),
            created_at: "2026-12-03T12:05:00Z".to_string(),
            hlc: hlc_turn,
        }],
    };
    let r = h
        .client
        .post(h.url("/v2/sync/push"))
        .header("Authorization", "Bearer tok-zk-admin")
        .json(&push_kms)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);

    let push_e2ee = PushRequest {
        writer_device_id: "dev-zk".to_string(),
        project_id: Some(proj_e2ee.clone()),
        events: vec![
            make_session_upsert_event(
                &proj_e2ee,
                e2ee_sess,
                "QuantumZebraPayloads42 支付机密",
                "quantum-zebra-e2ee",
                "dev-zk",
                1_765_000_005_100,
            ),
            make_head_advance_event(
                &proj_e2ee,
                e2ee_sess,
                "dev-zk",
                "main",
                1_765_000_005_200,
                0,
                b"e2ee-traj-head",
            ),
        ],
        objects: Vec::new(),
        enc_tier: None,
        // Even if a misbehaving client sends searchable_turns for an E2EE project, server MUST NOT index them!
        searchable_turns: vec![SearchableTurnInput {
            project_id: proj_e2ee.clone(),
            session_id: e2ee_sess,
            head_id: HeadId::new("dev-zk", HarnessId::ClaudeCode, "main"),
            turn_hash: ContentHash::from_bytes(sha256_bytes(b"e2ee-turn-1")),
            role: TurnRole::User,
            source_harness: HarnessId::ClaudeCode,
            content_text: "Top secret QuantumZebraPayloads42 must NEVER appear in server search!"
                .to_string(),
            code_commit_sha: Some("deadbeef".to_string()),
            code_branch: Some("secret".to_string()),
            pr_url: None,
            created_at: "2026-12-03T12:06:00Z".to_string(),
            hlc: hlc_turn,
        }],
    };
    let r = h
        .client
        .post(h.url("/v2/sync/push"))
        .header("Authorization", "Bearer tok-zk-admin")
        .json(&push_e2ee)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);

    // FTS5 trigram search (>= 3 chars) returns ONLY proj_kms, ZERO results from proj_e2ee!
    let search_fts = h
        .client
        .get(h.url("/v2/search?q=QuantumZebraPayloads42"))
        .header("Authorization", "Bearer tok-zk-admin")
        .send()
        .await
        .unwrap();
    assert_eq!(search_fts.status(), StatusCode::OK);
    let fts: SearchResponse = search_fts.json().await.unwrap();
    assert!(fts.used_fts);
    assert_eq!(fts.sessions.len(), 1);
    assert_eq!(fts.sessions[0].project_id, proj_kms);
    assert_eq!(fts.sessions[0].session_id, kms_sess);
    assert_eq!(fts.turns.len(), 1);
    assert_eq!(fts.turns[0].project_id, proj_kms);
    assert_eq!(
        fts.turns[0].pr_url.as_deref(),
        Some("https://github.com/acme/payments/pull/428")
    );

    // Short 2-char CJK LIKE fallback search ALSO excludes proj_e2ee!
    let search_cjk = h
        .client
        .get(h.url("/v2/search?q=%E6%94%AF%E4%BB%98"))
        .header("Authorization", "Bearer tok-zk-admin")
        .send()
        .await
        .unwrap();
    assert_eq!(search_cjk.status(), StatusCode::OK);
    let cjk: SearchResponse = search_cjk.json().await.unwrap();
    assert!(!cjk.used_fts);
    assert_eq!(cjk.sessions.len(), 1);
    assert_eq!(cjk.sessions[0].project_id, proj_kms);

    // Enterprise JSONL Trajectory Dataset Export links sessionId, headId, codeCommitSha, codeBranch, prUrl!
    let export_resp = h
        .client
        .get(h.url(&format!("/v2/export/trajectories?projectId={proj_kms}")))
        .header("Authorization", "Bearer tok-zk-admin")
        .send()
        .await
        .unwrap();
    assert_eq!(export_resp.status(), StatusCode::OK);
    assert!(export_resp
        .headers()
        .get("content-type")
        .unwrap()
        .to_str()
        .unwrap()
        .contains("application/x-ndjson"));

    let ndjson = export_resp.text().await.unwrap();
    let lines: Vec<&str> = ndjson.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(lines.len(), 1);
    let traj: TrajectoryRecord = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(traj.session_id, kms_sess);
    assert_eq!(traj.head_id, HeadId::new("dev-zk", HarnessId::ClaudeCode, "main"));
    assert_eq!(
        traj.code_commit_sha.as_deref(),
        Some("abcdef1234567890abcdef1234567890abcdef12")
    );
    assert_eq!(traj.code_branch.as_deref(), Some("feat/payment-idempotency"));
    assert_eq!(
        traj.pr_url.as_deref(),
        Some("https://github.com/acme/payments/pull/428")
    );
    assert_eq!(traj.turns.len(), 1);

    // Exporting E2EE project never leaks plaintext turns
    let e2ee_export = h
        .client
        .get(h.url(&format!("/v2/export/trajectories?projectId={proj_e2ee}")))
        .header("Authorization", "Bearer tok-zk-admin")
        .send()
        .await
        .unwrap();
    assert_eq!(e2ee_export.status(), StatusCode::OK);
    let e2ee_lines: Vec<TrajectoryRecord> = e2ee_export
        .text()
        .await
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(e2ee_lines.len(), 1);
    assert!(e2ee_lines[0].turns.is_empty());
}

// ---------------------------------------------------------------------------
// 8. P0-1 Regression: Prevent Zero-Knowledge E2EE Downgrade & Admin Purge on Upgrade
// ---------------------------------------------------------------------------

#[tokio::test]
async fn p0_1_prevents_e2ee_downgrade_on_push_and_purges_plaintext_on_admin_e2ee_switch() {
    let h = TestHarness::start().await;
    let org = OrgId::new("acme-p01").unwrap();
    let proj_e2ee = ProjectId::new("git-p01e2ee000000001").unwrap();
    let proj_upgrade = ProjectId::new("git-p01upgr000000002").unwrap();

    h.state
        .seed_principal(
            "tok-p01-admin",
            "org-admin",
            org.clone(),
            vec![Role::OrgAdmin],
            vec![(ALL_PROJECTS_WILDCARD.to_string(), Role::OrgAdmin)],
        )
        .await
        .unwrap();
    h.state
        .seed_principal(
            "tok-p01-writer",
            "proj-writer",
            org.clone(),
            vec![Role::ProjectWriter],
            vec![
                (proj_e2ee.to_string(), Role::ProjectWriter),
                (proj_upgrade.to_string(), Role::ProjectWriter),
            ],
        )
        .await
        .unwrap();

    // 1. OrgAdmin configures `proj_e2ee` as Zero-Knowledge E2EE (`e2ee_passphrase`)
    let cfg_resp = h
        .client
        .post(h.url("/v2/admin/projects"))
        .header("Authorization", "Bearer tok-p01-admin")
        .json(&AdminProjectRequest {
            project_id: proj_e2ee.clone(),
            name: Some("Zero-Knowledge Secret Vault".to_string()),
            enc_tier: EncTier::E2eePassphrase,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(cfg_resp.status(), StatusCode::OK);

    // Non-admin ProjectWriter CANNOT call /v2/admin/projects
    let writer_admin_attempt = h
        .client
        .post(h.url("/v2/admin/projects"))
        .header("Authorization", "Bearer tok-p01-writer")
        .json(&AdminProjectRequest {
            project_id: proj_e2ee.clone(),
            name: None,
            enc_tier: EncTier::EnterpriseKms,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(writer_admin_attempt.status(), StatusCode::FORBIDDEN);

    // 2. ProjectWriter tries to downgrade `proj_e2ee` via POST /v2/sync/push with `encTier: "enterprise_kms"`
    let sess_e2ee = SessionId::new_random_v7();
    let node = Hlc::node_id_from_device("evil-writer");
    let canary = "P01_E2EE_DOWNGRADE_CANARY_9911";
    let downgrade_push = PushRequest {
        writer_device_id: "evil-writer".to_string(),
        project_id: Some(proj_e2ee.clone()),
        events: vec![
            make_session_upsert_event(
                &proj_e2ee,
                sess_e2ee,
                canary,
                "p01-downgrade-attempt",
                "evil-writer",
                1_765_001_000_000,
            ),
            make_head_advance_event(
                &proj_e2ee,
                sess_e2ee,
                "evil-writer",
                "main",
                1_765_001_000_010,
                0,
                b"p01-downgrade",
            ),
        ],
        objects: Vec::new(),
        enc_tier: Some(EncTier::EnterpriseKms),
        searchable_turns: vec![SearchableTurnInput {
            project_id: proj_e2ee.clone(),
            session_id: sess_e2ee,
            head_id: HeadId::new("evil-writer", HarnessId::ClaudeCode, "main"),
            turn_hash: ContentHash::from_bytes(sha256_bytes(b"p01-turn-canary")),
            role: TurnRole::User,
            source_harness: HarnessId::ClaudeCode,
            content_text: format!("Should NEVER be indexed: {canary}"),
            code_commit_sha: None,
            code_branch: None,
            pr_url: None,
            created_at: "2026-12-03T13:00:00Z".to_string(),
            hlc: Hlc::new(1_765_001_000_020, 0, node).unwrap(),
        }],
    };
    let downgrade_resp = h
        .client
        .post(h.url("/v2/sync/push"))
        .header("Authorization", "Bearer tok-p01-writer")
        .json(&downgrade_push)
        .send()
        .await
        .unwrap();
    assert_eq!(
        downgrade_resp.status(),
        StatusCode::CONFLICT,
        "ProjectWriter pushing encTier=enterprise_kms onto E2EE project MUST receive 409 Conflict"
    );
    let err_text = downgrade_resp.text().await.unwrap();
    assert!(
        err_text.contains("ENC_TIER_MISMATCH"),
        "expected ENC_TIER_MISMATCH in error body, got: {err_text}"
    );

    // Zero turns and zero sessions must have been indexed!
    let search_after = h
        .client
        .get(h.url(&format!("/v2/search?q={canary}")))
        .header("Authorization", "Bearer tok-p01-admin")
        .send()
        .await
        .unwrap();
    assert_eq!(search_after.status(), StatusCode::OK);
    let search_res: SearchResponse = search_after.json().await.unwrap();
    assert!(
        search_res.turns.is_empty() && search_res.sessions.is_empty(),
        "rejected E2EE downgrade push must index ZERO turns/sessions, got: {search_res:?}"
    );

    // Project enc_tier must remain E2eePassphrase (KMS rotate still rejected with 403!)
    let kms_after = h
        .client
        .post(h.url("/v2/admin/kms/rotate"))
        .header("Authorization", "Bearer tok-p01-admin")
        .json(&KmsRotateRequest {
            project_id: Some(proj_e2ee.clone()),
            scope: None,
            kek_ref: None,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(kms_after.status(), StatusCode::FORBIDDEN);

    // 3. Admin upgrading an existing Enterprise KMS project to Zero-Knowledge E2EE MUST purge
    //    all existing plaintext rows from server_turns and FTS immediately!
    let sess_up = SessionId::new_random_v7();
    let purge_canary = "P01_PURGE_ON_UPGRADE_TOKEN_8877";
    let push_kms_ok = PushRequest {
        writer_device_id: "writer-box".to_string(),
        project_id: Some(proj_upgrade.clone()),
        events: vec![
            make_session_upsert_event(
                &proj_upgrade,
                sess_up,
                purge_canary,
                "p01-upgrade-session",
                "writer-box",
                1_765_001_100_000,
            ),
            make_head_advance_event(
                &proj_upgrade,
                sess_up,
                "writer-box",
                "main",
                1_765_001_100_010,
                0,
                b"p01-upgrade",
            ),
        ],
        objects: Vec::new(),
        enc_tier: Some(EncTier::EnterpriseKms),
        searchable_turns: vec![SearchableTurnInput {
            project_id: proj_upgrade.clone(),
            session_id: sess_up,
            head_id: HeadId::new("writer-box", HarnessId::ClaudeCode, "main"),
            turn_hash: ContentHash::from_bytes(sha256_bytes(b"p01-purge-turn")),
            role: TurnRole::Assistant,
            source_harness: HarnessId::ClaudeCode,
            content_text: format!("Indexed before upgrade: {purge_canary}"),
            code_commit_sha: None,
            code_branch: None,
            pr_url: None,
            created_at: "2026-12-03T13:05:00Z".to_string(),
            hlc: Hlc::new(1_765_001_100_020, 0, node).unwrap(),
        }],
    };
    let r_ok = h
        .client
        .post(h.url("/v2/sync/push"))
        .header("Authorization", "Bearer tok-p01-writer")
        .json(&push_kms_ok)
        .send()
        .await
        .unwrap();
    assert_eq!(r_ok.status(), StatusCode::OK);

    // Confirm indexed before upgrade
    let before_up: SearchResponse = h
        .client
        .get(h.url(&format!("/v2/search?q={purge_canary}")))
        .header("Authorization", "Bearer tok-p01-admin")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(before_up.turns.len(), 1);
    assert_eq!(before_up.sessions.len(), 1);

    // OrgAdmin upgrades `proj_upgrade` to E2eeX25519 -> immediate plaintext purge!
    let switch_resp = h
        .client
        .post(h.url("/v2/admin/projects"))
        .header("Authorization", "Bearer tok-p01-admin")
        .json(&AdminProjectRequest {
            project_id: proj_upgrade.clone(),
            name: None,
            enc_tier: EncTier::E2eeX25519,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(switch_resp.status(), StatusCode::OK);

    let after_up: SearchResponse = h
        .client
        .get(h.url(&format!("/v2/search?q={purge_canary}")))
        .header("Authorization", "Bearer tok-p01-admin")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        after_up.turns.is_empty() && after_up.sessions.is_empty(),
        "switching project to E2EE MUST purge existing plaintext turns & FTS rows, got: {after_up:?}"
    );
}

// ---------------------------------------------------------------------------
// 9. P0-2 Regression: Prevent Cross-Project RBAC Write Bypass via TagDelta
// ---------------------------------------------------------------------------

#[tokio::test]
async fn p0_2_prevents_cross_project_tag_delta_write_bypass_and_sse_leak() {
    let h = TestHarness::start().await;
    let org = OrgId::new("acme-p02").unwrap();
    let proj_a = ProjectId::new("git-p02proja00000001").unwrap();
    let proj_b = ProjectId::new("git-p02projb00000002").unwrap();

    h.state
        .seed_principal(
            "tok-p02-admin",
            "p02-admin",
            org.clone(),
            vec![Role::OrgAdmin],
            vec![(ALL_PROJECTS_WILDCARD.to_string(), Role::OrgAdmin)],
        )
        .await
        .unwrap();
    h.state
        .seed_principal(
            "tok-p02-writer-b",
            "writer-b",
            org.clone(),
            vec![Role::ProjectWriter],
            vec![(proj_b.to_string(), Role::ProjectWriter)],
        )
        .await
        .unwrap();
    h.state
        .seed_principal(
            "tok-p02-reader-a",
            "reader-a",
            org.clone(),
            vec![Role::ProjectReader],
            vec![(proj_a.to_string(), Role::ProjectReader)],
        )
        .await
        .unwrap();

    // 1. Admin creates a session in `proj_a` with initial tag "clean"
    let sess_a = SessionId::new_random_v7();
    let node_a = Hlc::node_id_from_device("dev-a");
    let setup_push = PushRequest {
        writer_device_id: "dev-a".to_string(),
        project_id: Some(proj_a.clone()),
        events: vec![
            make_session_upsert_event(
                &proj_a,
                sess_a,
                "Project A Protected Session",
                "proj-a-protected",
                "dev-a",
                1_765_002_000_000,
            ),
            HwalEvent {
                event_id: Uuid::now_v7(),
                hlc: Hlc::new(1_765_002_000_010, 0, node_a).unwrap(),
                payload: HwalEventPayload::TagDelta {
                    session_id: sess_a,
                    tag: "clean".to_string(),
                    op: TagOp::Add,
                },
            },
        ],
        objects: Vec::new(),
        enc_tier: Some(EncTier::EnterpriseKms),
        searchable_turns: Vec::new(),
    };
    let r = h
        .client
        .post(h.url("/v2/sync/push"))
        .header("Authorization", "Bearer tok-p02-admin")
        .json(&setup_push)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);

    // 2. Subscribe `reader-a` to live SSE on `proj_a` and consume initial `: ready` frame
    let sse_resp = h
        .client
        .get(h.url(&format!("/v2/sync/stream?projectId={proj_a}")))
        .header("Authorization", "Bearer tok-p02-reader-a")
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), StatusCode::OK);
    let mut sse_stream = sse_resp.bytes_stream();
    let ready = tokio::time::timeout(Duration::from_secs(3), sse_stream.next())
        .await
        .expect("SSE ready timeout")
        .expect("SSE stream ended")
        .expect("SSE chunk error");
    assert!(String::from_utf8_lossy(&ready).contains("ready"));

    // 3. `writer-b` (scoped ONLY to `proj_b`) sends a `TagDelta` targeting `sess_a` (in `proj_a`)
    //    while claiming top-level `projectId: proj_b` -> MUST be rejected with 403 Forbidden!
    let node_b = Hlc::node_id_from_device("dev-b");
    let evil_tag_push = PushRequest {
        writer_device_id: "dev-b".to_string(),
        project_id: Some(proj_b.clone()),
        events: vec![HwalEvent {
            event_id: Uuid::now_v7(),
            hlc: Hlc::new(1_765_002_000_100, 0, node_b).unwrap(),
            payload: HwalEventPayload::TagDelta {
                session_id: sess_a,
                tag: "injected-by-proj-b".to_string(),
                op: TagOp::Add,
            },
        }],
        objects: Vec::new(),
        enc_tier: Some(EncTier::EnterpriseKms),
        searchable_turns: Vec::new(),
    };
    let evil_resp = h
        .client
        .post(h.url("/v2/sync/push"))
        .header("Authorization", "Bearer tok-p02-writer-b")
        .json(&evil_tag_push)
        .send()
        .await
        .unwrap();
    assert_eq!(
        evil_resp.status(),
        StatusCode::FORBIDDEN,
        "cross-project TagDelta targeting session in proj_a MUST return 403 Forbidden"
    );

    // Cross-project SessionUpsert attempting to hijack `sess_a` under `proj_b` is ALSO rejected!
    let evil_hijack = PushRequest {
        writer_device_id: "dev-b".to_string(),
        project_id: Some(proj_b.clone()),
        events: vec![make_session_upsert_event(
            &proj_b,
            sess_a,
            "Hijacked Title",
            "hijacked",
            "dev-b",
            1_765_002_000_200,
        )],
        objects: Vec::new(),
        enc_tier: Some(EncTier::EnterpriseKms),
        searchable_turns: Vec::new(),
    };
    let hijack_resp = h
        .client
        .post(h.url("/v2/sync/push"))
        .header("Authorization", "Bearer tok-p02-writer-b")
        .json(&evil_hijack)
        .send()
        .await
        .unwrap();
    assert_eq!(hijack_resp.status(), StatusCode::FORBIDDEN);

    // 4. Verify `proj_a` events & tags are completely unchanged
    let pull_a: PullBatch = h
        .client
        .get(h.url(&format!("/v2/sync/pull?projectId={proj_a}")))
        .header("Authorization", "Bearer tok-p02-reader-a")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(pull_a.events.len(), 2, "proj_a must have ONLY the 2 original events");
    for ev in &pull_a.events {
        if let HwalEventPayload::TagDelta { tag, .. } = &ev.payload {
            assert_eq!(tag, "clean");
        }
    }

    // 5. Verify ZERO SSE event was emitted on `proj_a` by the rejected cross-project TagDelta!
    let no_sse = tokio::time::timeout(Duration::from_millis(250), sse_stream.next()).await;
    assert!(
        no_sse.is_err(),
        "rejected cross-project TagDelta MUST NOT emit any SSE event on proj_a!"
    );
}

// ---------------------------------------------------------------------------
// 10. P1-1 Regression: Cross-Project Presigned Object GET & Existence Oracle Guard
// ---------------------------------------------------------------------------

#[tokio::test]
async fn p1_1_blocks_cross_project_presign_get_and_put_existence_oracle() {
    let h = TestHarness::start().await;
    let org = OrgId::new("acme-p11").unwrap();
    let proj_a = ProjectId::new("git-p11proja00000001").unwrap();
    let proj_b = ProjectId::new("git-p11projb00000002").unwrap();

    h.state
        .seed_principal(
            "tok-p11-writer-a",
            "writer-a",
            org.clone(),
            vec![Role::ProjectWriter],
            vec![(proj_a.to_string(), Role::ProjectWriter)],
        )
        .await
        .unwrap();
    h.state
        .seed_principal(
            "tok-p11-writer-b",
            "writer-b",
            org.clone(),
            vec![Role::ProjectWriter],
            vec![(proj_b.to_string(), Role::ProjectWriter)],
        )
        .await
        .unwrap();
    h.state
        .seed_principal(
            "tok-p11-reader-b",
            "reader-b",
            org.clone(),
            vec![Role::ProjectReader],
            vec![(proj_b.to_string(), Role::ProjectReader)],
        )
        .await
        .unwrap();

    // 1. `writer-a` pushes a HeadAdvance with `(pack_a, chunk_a)` to `proj_a`
    let ev_a = make_head_advance_event(
        &proj_a,
        SessionId::new_random_v7(),
        "laptop-a",
        "main",
        1_765_003_000_000,
        0,
        b"proj-a-exclusive-blob",
    );
    let (pack_a, chunk_a) = match &ev_a.payload {
        HwalEventPayload::HeadAdvance {
            pack_hash,
            required_chunks,
            ..
        } => (pack_hash.clone(), required_chunks[0].clone()),
        _ => unreachable!(),
    };
    let push_a = h
        .client
        .post(h.url("/v2/sync/push"))
        .header("Authorization", "Bearer tok-p11-writer-a")
        .json(&PushRequest {
            writer_device_id: "laptop-a".to_string(),
            project_id: Some(proj_a.clone()),
            events: vec![ev_a],
            objects: Vec::new(),
            enc_tier: Some(EncTier::EnterpriseKms),
            searchable_turns: Vec::new(),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(push_a.status(), StatusCode::OK);

    // 2. `reader-b` (ProjectReader on `proj_b`) tries to presign GET `pack_a` / `chunk_a` under `proj_b`
    //    -> MUST fail with 403 Forbidden!
    let cross_get = h
        .client
        .post(h.url("/v2/objects/presign"))
        .header("Authorization", "Bearer tok-p11-reader-b")
        .json(&PresignRequest {
            org_id: Some(org.clone()),
            project_id: proj_b.clone(),
            direction: PresignDirection::Get,
            objects: vec![
                PresignObjectItem {
                    kind: ObjectKind::Pack,
                    hash: pack_a.clone(),
                    size_bytes: None,
                },
                PresignObjectItem {
                    kind: ObjectKind::Chunk,
                    hash: chunk_a.clone(),
                    size_bytes: None,
                },
            ],
            expires_in_secs: Some(300),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(
        cross_get.status(),
        StatusCode::FORBIDDEN,
        "ProjectReader on proj_b MUST get 403 trying to presign GET an object belonging only to proj_a"
    );

    // 3. `writer-b` calls presign PUT on `proj_b` for `chunk_a` (which ONLY exists in `proj_a`)
    //    -> MUST return `alreadyPresent: false` (zero cross-project existence oracle)!
    let cross_put = h
        .client
        .post(h.url("/v2/objects/presign"))
        .header("Authorization", "Bearer tok-p11-writer-b")
        .json(&PresignRequest {
            org_id: Some(org.clone()),
            project_id: proj_b.clone(),
            direction: PresignDirection::Put,
            objects: vec![PresignObjectItem {
                kind: ObjectKind::Chunk,
                hash: chunk_a.clone(),
                size_bytes: Some(1024),
            }],
            expires_in_secs: Some(300),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(cross_put.status(), StatusCode::OK);
    let cross_put_body: PresignResponse = cross_put.json().await.unwrap();
    assert_eq!(cross_put_body.deduped_count, 0);
    assert!(
        !cross_put_body.items[0].already_present,
        "presign PUT on proj_b MUST NOT leak existence of proj_a's chunk!"
    );
    assert!(cross_put_body.items[0].url.is_some());

    // 4. Same-project `writer-a` still gets full instant dedup (`alreadyPresent: true`) on `proj_a`
    //    and authorized presign GET on `proj_a`!
    let same_put: PresignResponse = h
        .client
        .post(h.url("/v2/objects/presign"))
        .header("Authorization", "Bearer tok-p11-writer-a")
        .json(&PresignRequest {
            org_id: Some(org.clone()),
            project_id: proj_a.clone(),
            direction: PresignDirection::Put,
            objects: vec![PresignObjectItem {
                kind: ObjectKind::Chunk,
                hash: chunk_a.clone(),
                size_bytes: Some(1024),
            }],
            expires_in_secs: Some(300),
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(same_put.deduped_count, 1);
    assert!(same_put.items[0].already_present && same_put.items[0].url.is_none());

    let same_get = h
        .client
        .post(h.url("/v2/objects/presign"))
        .header("Authorization", "Bearer tok-p11-writer-a")
        .json(&PresignRequest {
            org_id: Some(org),
            project_id: proj_a,
            direction: PresignDirection::Get,
            objects: vec![PresignObjectItem {
                kind: ObjectKind::Chunk,
                hash: chunk_a,
                size_bytes: None,
            }],
            expires_in_secs: Some(300),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(same_get.status(), StatusCode::OK);
}

// ---------------------------------------------------------------------------
// 11. P1-4 Regression: RBAC SQL-Level Pushdown (Zero Post-Filter Truncation)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn p1_4_rbac_sql_pushdown_prevents_search_and_trajectory_export_truncation() {
    let h = TestHarness::start().await;
    let org = OrgId::new("acme-p14").unwrap();
    let proj_unauth = ProjectId::new("git-p14unauth0000001").unwrap();
    let proj_auth = ProjectId::new("git-p14auth000000002").unwrap();

    h.state
        .seed_principal(
            "tok-p14-admin",
            "p14-admin",
            org.clone(),
            vec![Role::OrgAdmin],
            vec![(ALL_PROJECTS_WILDCARD.to_string(), Role::OrgAdmin)],
        )
        .await
        .unwrap();
    h.state
        .seed_principal(
            "tok-p14-reader",
            "scoped-reader",
            org.clone(),
            vec![Role::ProjectReader],
            vec![(proj_auth.to_string(), Role::ProjectReader)],
        )
        .await
        .unwrap();

    let node = Hlc::node_id_from_device("seeder");

    // 1. Insert 25 matching sessions, heads, and turns in `proj_unauth` (pushed BEFORE `proj_auth`,
    //    giving them earlier server_seq and higher HLCs / overwhelming a `limit = 5` post-filter!)
    for i in 0..25usize {
        let sid = SessionId::new_random_v7();
        let ts = 1_765_010_000_000 + (i as u64) * 100;
        let head = HeadId::new("seeder", HarnessId::ClaudeCode, &format!("unauth-{i}"));
        let push = PushRequest {
            writer_device_id: "seeder".to_string(),
            project_id: Some(proj_unauth.clone()),
            events: vec![
                make_session_upsert_event(
                    &proj_unauth,
                    sid,
                    &format!("SharedKeyword99 支付 Unauth #{i}"),
                    &format!("unauth-slug-{i}"),
                    "seeder",
                    ts + 50_000, // Newer updated_hlc so unauthorized rows would win ORDER BY DESC!
                ),
                make_head_advance_event(
                    &proj_unauth,
                    sid,
                    "seeder",
                    &format!("unauth-{i}"),
                    ts,
                    0,
                    format!("unauth-head-{i}").as_bytes(),
                ),
            ],
            objects: Vec::new(),
            enc_tier: Some(EncTier::EnterpriseKms),
            searchable_turns: vec![SearchableTurnInput {
                project_id: proj_unauth.clone(),
                session_id: sid,
                head_id: head,
                turn_hash: ContentHash::from_bytes(sha256_bytes(format!("unauth-t-{i}").as_bytes())),
                role: TurnRole::Assistant,
                source_harness: HarnessId::ClaudeCode,
                content_text: format!("SharedKeyword99 支付 unauthorized turn number {i}"),
                code_commit_sha: None,
                code_branch: None,
                pr_url: None,
                created_at: "2026-12-03T13:10:00Z".to_string(),
                hlc: Hlc::new(ts + 50_000, 0, node).unwrap(),
            }],
        };
        let r = h
            .client
            .post(h.url("/v2/sync/push"))
            .header("Authorization", "Bearer tok-p14-admin")
            .json(&push)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
    }

    // 2. Insert 3 matching sessions, heads, and turns in `proj_auth`
    for i in 0..3usize {
        let sid = SessionId::new_random_v7();
        let ts = 1_765_010_000_000 + (i as u64) * 100;
        let head = HeadId::new("seeder", HarnessId::ClaudeCode, &format!("auth-{i}"));
        let push = PushRequest {
            writer_device_id: "seeder".to_string(),
            project_id: Some(proj_auth.clone()),
            events: vec![
                make_session_upsert_event(
                    &proj_auth,
                    sid,
                    &format!("SharedKeyword99 支付 Auth #{i}"),
                    &format!("auth-slug-{i}"),
                    "seeder",
                    ts,
                ),
                make_head_advance_event(
                    &proj_auth,
                    sid,
                    "seeder",
                    &format!("auth-{i}"),
                    ts,
                    1,
                    format!("auth-head-{i}").as_bytes(),
                ),
            ],
            objects: Vec::new(),
            enc_tier: Some(EncTier::EnterpriseKms),
            searchable_turns: vec![SearchableTurnInput {
                project_id: proj_auth.clone(),
                session_id: sid,
                head_id: head,
                turn_hash: ContentHash::from_bytes(sha256_bytes(format!("auth-t-{i}").as_bytes())),
                role: TurnRole::Assistant,
                source_harness: HarnessId::ClaudeCode,
                content_text: format!("SharedKeyword99 支付 authorized turn number {i}"),
                code_commit_sha: None,
                code_branch: None,
                pr_url: None,
                created_at: "2026-12-03T13:15:00Z".to_string(),
                hlc: Hlc::new(ts, 1, node).unwrap(),
            }],
        };
        let r = h
            .client
            .post(h.url("/v2/sync/push"))
            .header("Authorization", "Bearer tok-p14-admin")
            .json(&push)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
    }

    // 3. FTS5 search (`limit=5`) as `scoped-reader` (NO explicit projectId filter!) -> ALL 3 authorized hits!
    let fts_resp = h
        .client
        .get(h.url("/v2/search?q=SharedKeyword99&limit=5"))
        .header("Authorization", "Bearer tok-p14-reader")
        .send()
        .await
        .unwrap();
    assert_eq!(fts_resp.status(), StatusCode::OK);
    let fts: SearchResponse = fts_resp.json().await.unwrap();
    assert!(fts.used_fts);
    assert_eq!(
        fts.turns.len(),
        3,
        "FTS5 search MUST return all 3 authorized turns without post-filter truncation"
    );
    assert_eq!(
        fts.sessions.len(),
        3,
        "FTS5 search MUST return all 3 authorized sessions without post-filter truncation"
    );
    assert!(fts.turns.iter().all(|t| t.project_id == proj_auth));
    assert!(fts.sessions.iter().all(|s| s.project_id == proj_auth));

    // 4. Short 2-char CJK LIKE search (`limit=5`) as `scoped-reader` -> ALL 3 authorized hits!
    let like_resp = h
        .client
        .get(h.url("/v2/search?q=%E6%94%AF%E4%BB%98&limit=5"))
        .header("Authorization", "Bearer tok-p14-reader")
        .send()
        .await
        .unwrap();
    assert_eq!(like_resp.status(), StatusCode::OK);
    let like: SearchResponse = like_resp.json().await.unwrap();
    assert!(!like.used_fts);
    assert_eq!(
        like.turns.len(),
        3,
        "short LIKE search MUST return all 3 authorized turns without post-filter truncation"
    );
    assert_eq!(
        like.sessions.len(),
        3,
        "short LIKE search MUST return all 3 authorized sessions without post-filter truncation"
    );
    assert!(like.turns.iter().all(|t| t.project_id == proj_auth));
    assert!(like.sessions.iter().all(|s| s.project_id == proj_auth));

    // 5. Trajectory export (`limit=5`) as `scoped-reader` -> ALL 3 authorized trajectories!
    let traj_resp = h
        .client
        .get(h.url("/v2/export/trajectories?limit=5"))
        .header("Authorization", "Bearer tok-p14-reader")
        .send()
        .await
        .unwrap();
    assert_eq!(traj_resp.status(), StatusCode::OK);
    let traj_lines: Vec<TrajectoryRecord> = traj_resp
        .text()
        .await
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(
        traj_lines.len(),
        3,
        "trajectory export MUST return all 3 authorized records without post-filter truncation"
    );
    assert!(traj_lines.iter().all(|t| t.project_id == proj_auth));
}

// ---------------------------------------------------------------------------
// 12. Vault Key RBAC Revoked-Grants Bypass & Strict scopeKey Prefix Validation
// ---------------------------------------------------------------------------

#[tokio::test]
async fn vault_key_rbac_blocks_revoked_grants_and_validates_scope_key_prefixes() {
    let h = TestHarness::start().await;
    let org = OrgId::new("acme-vault-rbac").unwrap();
    let proj_a = ProjectId::new("git-vaulta0000000001").unwrap();
    let proj_b = ProjectId::new("git-vaultb0000000002").unwrap();

    h.state
        .seed_principal(
            "tok-vault-admin",
            "vault-admin",
            org.clone(),
            vec![Role::OrgAdmin],
            vec![(ALL_PROJECTS_WILDCARD.to_string(), Role::OrgAdmin)],
        )
        .await
        .unwrap();
    h.state
        .seed_principal(
            "tok-vault-writer",
            "vault-writer",
            org.clone(),
            vec![Role::ProjectWriter],
            vec![(proj_a.to_string(), Role::ProjectWriter)],
        )
        .await
        .unwrap();
    h.state
        .seed_principal(
            "tok-vault-reader",
            "vault-reader",
            org.clone(),
            vec![Role::ProjectReader],
            vec![(proj_a.to_string(), Role::ProjectReader)],
        )
        .await
        .unwrap();

    let org_scope_key = format!("org:{org}");
    let proj_a_scope_key = format!("proj:{proj_a}");
    let proj_b_scope_key = format!("proj:{proj_b}");

    let make_vault_meta = |scope_key: &str, key_id: &str| VaultKeyMeta {
        key_id: key_id.to_string(),
        scope: KeyScope::Vault(scope_key.to_string()),
        enc_tier: EncTier::E2eePassphrase,
        wrapped_dek_b64: BASE64_STANDARD.encode(b"wrapped-dek-ciphertext-placeholder-32b"),
        kek_ref: "argon2id:m=19456,t=2,p=1:c2FsdHNhbHRzYWx0c2FsdA==".to_string(),
        status: VaultKeyStatus::Active,
        created_at: "2026-12-03T14:00:00Z".to_string(),
    };

    // 1. Valid "org:<org_id>" and "proj:<project_id>" scopes work cleanly on PUT + GET.
    let org_meta = make_vault_meta(&org_scope_key, "org-vault-v1");
    let put_org_resp = h
        .client
        .put(h.url("/v2/vault/key"))
        .header("Authorization", "Bearer tok-vault-writer")
        .json(&VaultKeyPutRequest {
            project_id: None,
            scope_key: org_scope_key.clone(),
            vault_key: org_meta.clone(),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(put_org_resp.status(), StatusCode::OK);
    let put_org: VaultKeyPutResponse = put_org_resp.json().await.unwrap();
    assert!(put_org.created);
    assert_eq!(put_org.scope_key, org_scope_key);
    assert_eq!(put_org.vault_key, org_meta);

    let proj_meta = make_vault_meta(&proj_a_scope_key, "proj-a-vault-v1");
    let put_proj_resp = h
        .client
        .put(h.url("/v2/vault/key"))
        .header("Authorization", "Bearer tok-vault-writer")
        .json(&VaultKeyPutRequest {
            project_id: Some(proj_a.clone()),
            scope_key: proj_a_scope_key.clone(),
            vault_key: proj_meta.clone(),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(put_proj_resp.status(), StatusCode::OK);
    let put_proj: VaultKeyPutResponse = put_proj_resp.json().await.unwrap();
    assert!(put_proj.created);
    assert_eq!(put_proj.scope_key, proj_a_scope_key);
    assert_eq!(put_proj.vault_key, proj_meta);

    // Authorized ProjectReader CAN read both default "org:<org_id>" and "proj:<proj_a>"
    let reader_get_default = h
        .client
        .get(h.url("/v2/vault/key"))
        .header("Authorization", "Bearer tok-vault-reader")
        .send()
        .await
        .unwrap();
    assert_eq!(reader_get_default.status(), StatusCode::OK);
    let get_default_body: VaultKeyGetResponse = reader_get_default.json().await.unwrap();
    assert_eq!(get_default_body.scope_key, org_scope_key);
    assert_eq!(get_default_body.vault_key.as_ref(), Some(&org_meta));

    let reader_get_proj = h
        .client
        .get(h.url("/v2/vault/key"))
        .query(&[("scopeKey", proj_a_scope_key.as_str())])
        .header("Authorization", "Bearer tok-vault-reader")
        .send()
        .await
        .unwrap();
    assert_eq!(reader_get_proj.status(), StatusCode::OK);
    let get_proj_body: VaultKeyGetResponse = reader_get_proj.json().await.unwrap();
    assert_eq!(get_proj_body.scope_key, proj_a_scope_key);
    assert_eq!(get_proj_body.vault_key.as_ref(), Some(&proj_meta));

    // Cross-project and cross-org scopeKeys are rejected with 403 Forbidden
    let reader_get_proj_b = h
        .client
        .get(h.url("/v2/vault/key"))
        .query(&[("scopeKey", proj_b_scope_key.as_str())])
        .header("Authorization", "Bearer tok-vault-reader")
        .send()
        .await
        .unwrap();
    assert_eq!(reader_get_proj_b.status(), StatusCode::FORBIDDEN);

    let writer_put_proj_b = h
        .client
        .put(h.url("/v2/vault/key"))
        .header("Authorization", "Bearer tok-vault-writer")
        .json(&VaultKeyPutRequest {
            project_id: None,
            scope_key: proj_b_scope_key.clone(),
            vault_key: make_vault_meta(&proj_b_scope_key, "proj-b-vault-v1"),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(writer_put_proj_b.status(), StatusCode::FORBIDDEN);

    let reader_put_proj_a = h
        .client
        .put(h.url("/v2/vault/key"))
        .header("Authorization", "Bearer tok-vault-reader")
        .json(&VaultKeyPutRequest {
            project_id: Some(proj_a.clone()),
            scope_key: proj_a_scope_key.clone(),
            vault_key: proj_meta.clone(),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(reader_put_proj_a.status(), StatusCode::FORBIDDEN);

    let cross_org_get = h
        .client
        .get(h.url("/v2/vault/key"))
        .query(&[("scopeKey", "org:other-tenant")])
        .header("Authorization", "Bearer tok-vault-admin")
        .send()
        .await
        .unwrap();
    assert_eq!(cross_org_get.status(), StatusCode::FORBIDDEN);

    let cross_org_put = h
        .client
        .put(h.url("/v2/vault/key"))
        .header("Authorization", "Bearer tok-vault-admin")
        .json(&VaultKeyPutRequest {
            project_id: None,
            scope_key: "org:other-tenant".to_string(),
            vault_key: make_vault_meta("org:other-tenant", "cross-org-v1"),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(cross_org_put.status(), StatusCode::FORBIDDEN);

    // 2. NEW P2: Unknown / malformed scopeKey values MUST return 400 Bad Request (INVALID_SCOPE_KEY)
    //    on BOTH GET /v2/vault/key and PUT /v2/vault/key.
    for bad_scope in [
        "foo",
        "vault:bar",
        "proj:",
        "org:",
        "proj:..",
        "proj:bad/path",
        "org:bad/path",
        "proj: spaced",
    ] {
        let get_resp = h
            .client
            .get(h.url("/v2/vault/key"))
            .query(&[("scopeKey", bad_scope)])
            .header("Authorization", "Bearer tok-vault-admin")
            .send()
            .await
            .unwrap();
        assert_eq!(
            get_resp.status(),
            StatusCode::BAD_REQUEST,
            "GET /v2/vault/key with invalid scopeKey '{bad_scope}' MUST return 400 Bad Request"
        );
        let get_err = get_resp.text().await.unwrap();
        assert!(
            get_err.contains("INVALID_SCOPE_KEY"),
            "expected INVALID_SCOPE_KEY on GET for '{bad_scope}', got: {get_err}"
        );

        let put_resp = h
            .client
            .put(h.url("/v2/vault/key"))
            .header("Authorization", "Bearer tok-vault-admin")
            .json(&VaultKeyPutRequest {
                project_id: None,
                scope_key: bad_scope.to_string(),
                vault_key: make_vault_meta(bad_scope, "bad-scope-v1"),
            })
            .send()
            .await
            .unwrap();
        assert_eq!(
            put_resp.status(),
            StatusCode::BAD_REQUEST,
            "PUT /v2/vault/key with invalid scopeKey '{bad_scope}' MUST return 400 Bad Request"
        );
        let put_err = put_resp.text().await.unwrap();
        assert!(
            put_err.contains("INVALID_SCOPE_KEY"),
            "expected INVALID_SCOPE_KEY on PUT for '{bad_scope}', got: {put_err}"
        );
    }

    // Empty scopeKey on PUT MUST also return 400 Bad Request (INVALID_SCOPE_KEY).
    let put_empty_scope = h
        .client
        .put(h.url("/v2/vault/key"))
        .header("Authorization", "Bearer tok-vault-admin")
        .json(&VaultKeyPutRequest {
            project_id: None,
            scope_key: "   ".to_string(),
            vault_key: org_meta.clone(),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(put_empty_scope.status(), StatusCode::BAD_REQUEST);
    assert!(put_empty_scope.text().await.unwrap().contains("INVALID_SCOPE_KEY"));

    // 3. NEW P1: Revoke reader's per-project grant while keeping its token & [Role::ProjectReader].
    //    readable_projects().is_empty() is now true -> GET /v2/vault/key (with NO projectId!) MUST return 403!
    let revoke_reader_resp = h
        .client
        .post(h.url("/v2/admin/rbac/grants"))
        .header("Authorization", "Bearer tok-vault-admin")
        .json(&AdminRbacGrantRequest {
            actor_id: "vault-reader".to_string(),
            bearer_token: None,
            org_roles: None,
            project_id: Some(proj_a.to_string()),
            role: None,
            revoke: true,
            revoke_token: false,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(revoke_reader_resp.status(), StatusCode::OK);

    let revoked_reader_get = h
        .client
        .get(h.url("/v2/vault/key"))
        .header("Authorization", "Bearer tok-vault-reader")
        .send()
        .await
        .unwrap();
    assert_eq!(
        revoked_reader_get.status(),
        StatusCode::FORBIDDEN,
        "ProjectReader with revoked per-project grants MUST get 403 Forbidden on GET /v2/vault/key without projectId"
    );

    let revoked_reader_get_org_scope = h
        .client
        .get(h.url("/v2/vault/key"))
        .query(&[("scopeKey", org_scope_key.as_str())])
        .header("Authorization", "Bearer tok-vault-reader")
        .send()
        .await
        .unwrap();
    assert_eq!(revoked_reader_get_org_scope.status(), StatusCode::FORBIDDEN);

    let revoked_reader_get_proj_scope = h
        .client
        .get(h.url("/v2/vault/key"))
        .query(&[("scopeKey", proj_a_scope_key.as_str())])
        .header("Authorization", "Bearer tok-vault-reader")
        .send()
        .await
        .unwrap();
    assert_eq!(revoked_reader_get_proj_scope.status(), StatusCode::FORBIDDEN);

    // Revoke writer's per-project grant while keeping its token & [Role::ProjectWriter]
    // -> BOTH GET /v2/vault/key and PUT /v2/vault/key (without projectId) MUST return 403!
    let revoke_writer_resp = h
        .client
        .post(h.url("/v2/admin/rbac/grants"))
        .header("Authorization", "Bearer tok-vault-admin")
        .json(&AdminRbacGrantRequest {
            actor_id: "vault-writer".to_string(),
            bearer_token: None,
            org_roles: None,
            project_id: Some(proj_a.to_string()),
            role: None,
            revoke: true,
            revoke_token: false,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(revoke_writer_resp.status(), StatusCode::OK);

    let revoked_writer_get = h
        .client
        .get(h.url("/v2/vault/key"))
        .header("Authorization", "Bearer tok-vault-writer")
        .send()
        .await
        .unwrap();
    assert_eq!(revoked_writer_get.status(), StatusCode::FORBIDDEN);

    let revoked_writer_put = h
        .client
        .put(h.url("/v2/vault/key"))
        .header("Authorization", "Bearer tok-vault-writer")
        .json(&VaultKeyPutRequest {
            project_id: None,
            scope_key: org_scope_key.clone(),
            vault_key: org_meta.clone(),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(revoked_writer_put.status(), StatusCode::FORBIDDEN);

    // OrgAdmin continues working cleanly for both org and project vault key scopes.
    let admin_get_org = h
        .client
        .get(h.url("/v2/vault/key"))
        .header("Authorization", "Bearer tok-vault-admin")
        .send()
        .await
        .unwrap();
    assert_eq!(admin_get_org.status(), StatusCode::OK);
    let admin_org_body: VaultKeyGetResponse = admin_get_org.json().await.unwrap();
    assert_eq!(admin_org_body.vault_key.as_ref(), Some(&org_meta));
}
