use huma_core::cas::{CasStore, LocalCasStore};
use huma_core::db::V2Database;
use huma_core::dlp::DefaultDlpScanner;
use huma_core::fingerprint::ProjectIdentity;
use huma_core::hlc::HlcClock;
use huma_core::ids::{HarnessId, ProjectId};
use huma_core::ingest::{ingest_exported_session, IngestArtifact, IngestRequest, IngestTurn};
use huma_core::model::{ArtifactKind, ProjectKind, SnapshotKind, TurnRole, TurnStatus, TurnType};
use huma_core::traits::DlpPolicy;
use huma_storage::mode_a::HydrationMode;
use huma_storage::proxy::{
    is_tailnet_host, set_active_tailnet_proxy, TailnetProxyConfig,
};
use huma_storage::tailscale::{
    decode_cas_batch_frames, encode_cas_batch_frames, spawn_peer_sync_server, CasBatchItem,
    CasItemKind, PeerSyncOptions, PeerSyncServerConfig, PeerVaultSnapshot, TailscalePeerClient,
    TailscalePeerEndpoint, DEFAULT_TAILSCALE_MESH_PORT,
};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tempfile::TempDir;

struct TestPeerNode {
    _dir: TempDir,
    db: Arc<V2Database>,
    cas: Arc<LocalCasStore>,
    clock: Arc<HlcClock>,
    device_id: String,
    device_name: String,
}

impl TestPeerNode {
    fn new(device_id: &str, device_name: &str) -> Self {
        let dir = TempDir::new().expect("tempdir");
        let db = Arc::new(V2Database::open(dir.path().join("index.db")).expect("open db"));
        let cas = Arc::new(LocalCasStore::open(dir.path()).expect("open cas"));
        let clock = Arc::new(HlcClock::for_device(device_id));
        Self {
            _dir: dir,
            db,
            cas,
            clock,
            device_id: device_id.to_string(),
            device_name: device_name.to_string(),
        }
    }

    fn ingest_sample(&self, conv_id: &str, title: &str, user_msg: &str, mirror_bytes: Option<&[u8]>) {
        let scanner = DefaultDlpScanner::new();
        let mut artifacts = vec![IngestArtifact {
            relative_path: "plan.md".to_string(),
            artifact_kind: ArtifactKind::User,
            bytes: format!("# {title}\nImplementation steps.\n").into_bytes(),
            mime_type: Some("text/markdown".to_string()),
        }];
        if let Some(raw) = mirror_bytes {
            artifacts.push(IngestArtifact {
                relative_path: ".huma-native/antigravity/conversation.pb".to_string(),
                artifact_kind: ArtifactKind::NativeMirror,
                bytes: raw.to_vec(),
                mime_type: Some("application/octet-stream".to_string()),
            });
        }
        let req = IngestRequest {
            device_id: self.device_id.clone(),
            harness: HarnessId::ClaudeCode,
            conversation_id: Some(conv_id.to_string()),
            title: title.to_string(),
            project_identity_override: Some(ProjectIdentity {
                project_id: ProjectId::new("git-0123456789abcdef").unwrap(),
                name: "huma-repo".to_string(),
                kind: ProjectKind::Git,
                root_path: None,
                git_root_commit: Some("0123456789abcdef0123456789abcdef01234567".to_string()),
                git_remote_url: Some("github.com/langchou/huma".to_string()),
                raw_git_remote_url: None,
                code_commit_sha: None,
                code_branch: None,
            }),
            created_at: "2026-12-09T02:00:00Z".to_string(),
            updated_at: "2026-12-09T02:05:00Z".to_string(),
            turns: vec![
                IngestTurn {
                    step_index: Some(0),
                    role: TurnRole::User,
                    turn_type: TurnType::Message,
                    content: user_msg.to_string(),
                    thinking: None,
                    tool_calls: Vec::new(),
                    model: Some("claude-sonnet".to_string()),
                    status: TurnStatus::Completed,
                    usage: None,
                    code_provenance: None,
                    created_at: "2026-12-09T02:00:01Z".to_string(),
                    metadata: None,
                },
                IngestTurn {
                    step_index: Some(1),
                    role: TurnRole::Assistant,
                    turn_type: TurnType::Message,
                    content: format!("Completed analysis for {title}."),
                    thinking: None,
                    tool_calls: Vec::new(),
                    model: Some("claude-sonnet".to_string()),
                    status: TurnStatus::Completed,
                    usage: None,
                    code_provenance: None,
                    created_at: "2026-12-09T02:01:00Z".to_string(),
                    metadata: None,
                },
            ],
            tags: vec!["tailscale".to_string()],
            artifacts,
            snapshot_kind: SnapshotKind::HeadLatest,
            ..Default::default()
        };
        ingest_exported_session(
            &req,
            &self.db,
            self.cas.as_ref(),
            &self.clock,
            &scanner,
            &DlpPolicy::personal_e2ee_default(),
        )
        .expect("ingest sample");
    }

    fn snapshot(&self) -> PeerVaultSnapshot {
        PeerVaultSnapshot {
            db: Arc::clone(&self.db),
            cas: Arc::clone(&self.cas),
            device_id: self.device_id.clone(),
            device_name: self.device_name.clone(),
            huma_version: "2.4.2".to_string(),
        }
    }
}

#[test]
fn tailnet_host_detection_matches_magicdns_cgnat_and_ula() {
    assert!(is_tailnet_host("huma-macstudio.tail1234.ts.net"));
    assert!(is_tailnet_host("NAS.TAIL99.TS.NET."));
    assert!(is_tailnet_host("100.64.0.1"));
    assert!(is_tailnet_host("100.127.255.254"));
    assert!(is_tailnet_host("fd7a:115c:a1e0::1"));
    assert!(is_tailnet_host("[fd7a:115c:a1e0::2]"));

    assert!(!is_tailnet_host("100.63.255.255"));
    assert!(!is_tailnet_host("100.128.0.1"));
    assert!(!is_tailnet_host("127.0.0.1"));
    assert!(!is_tailnet_host("example.com"));
    assert!(!is_tailnet_host("r2.cloudflarestorage.com"));
}

#[test]
fn cas_batch_frame_roundtrip_and_tamper_detection() {
    let node = TestPeerNode::new("dev-a", "MacBook");
    let receipt = node.cas.put_chunk_raw(b"tailscale-chunk-payload").unwrap();
    let wire = node
        .cas
        .read_chunk_wire(receipt.chunk_hash.as_str())
        .unwrap()
        .unwrap();

    let encoded = encode_cas_batch_frames(&[CasBatchItem {
        kind: CasItemKind::Chunk,
        hash: receipt.chunk_hash.clone(),
        wire_bytes: wire.clone(),
    }])
    .unwrap();
    let decoded = decode_cas_batch_frames(&encoded).unwrap();
    assert_eq!(decoded.len(), 1);
    assert_eq!(decoded[0].kind, CasItemKind::Chunk);
    assert_eq!(decoded[0].hash, receipt.chunk_hash);
    assert_eq!(decoded[0].wire_bytes, wire);

    // Bad magic rejected
    let mut corrupted = encoded.clone();
    corrupted[0] = b'X';
    assert!(decode_cas_batch_frames(&corrupted).is_err());

    // Tampered chunk bytes rejected by LocalCasStore::put_chunk_wire SHA-256 verification
    let target = TestPeerNode::new("dev-b", "MacStudio");
    let mut tampered_wire = wire;
    let last = tampered_wire.len() - 1;
    tampered_wire[last] ^= 0xff;
    assert!(target
        .cas
        .put_chunk_wire(receipt.chunk_hash.as_str(), &tampered_wire)
        .is_err());
}

#[tokio::test]
async fn peer_sync_cold_incremental_transitive_and_ondemand_hydration() {
    let token_a = "internal-token-node-a-0123456789";
    let token_b = "internal-token-node-b-0123456789";

    let node_a = TestPeerNode::new("dev-macbook-a", "Work MacBook");
    let node_b = TestPeerNode::new("dev-macstudio-b", "Home Mac Studio");
    let node_c = TestPeerNode::new("dev-linux-c", "Dev Workstation");

    let mirror_payload = vec![0xABu8; 96 * 1024]; // 96 KiB native mirror blob
    node_a.ingest_sample(
        "conv-alpha",
        "Tailscale Mesh Design",
        "Let's design built-in tsnet mesh sync.",
        Some(&mirror_payload),
    );
    node_b.ingest_sample(
        "conv-beta",
        "Home Studio Session",
        "Benchmarking Rust FTS5 queries.",
        None,
    );

    let nudge_count_a = Arc::new(AtomicUsize::new(0));
    let nudge_counter_clone = Arc::clone(&nudge_count_a);
    let snap_a = node_a.snapshot();
    let srv_a = spawn_peer_sync_server(PeerSyncServerConfig {
        internal_token: token_a.to_string(),
        vault_provider: Arc::new(move || Ok(snap_a.clone())),
        on_nudge: Some(Arc::new(move |_peer, _req| {
            nudge_counter_clone.fetch_add(1, Ordering::SeqCst);
        })),
    })
    .await
    .expect("spawn server A");

    // 1. Unauthorized call without internal token must fail with Auth error.
    let unauth_client = TailscalePeerClient::new(TailscalePeerEndpoint {
        peer_id: "node-a".to_string(),
        peer_name: "Work MacBook".to_string(),
        base_url: srv_a.base_url(),
        tailnet_proxy: None,
        direct_internal_token: Some("wrong-token-value-12345".to_string()),
    })
    .unwrap();
    assert!(unauth_client.hello().await.is_err());

    // 2. Node B pulls from Node A with OnDemand hydration + nudge.
    let client_b_to_a = TailscalePeerClient::new(TailscalePeerEndpoint {
        peer_id: "node-a".to_string(),
        peer_name: "Work MacBook".to_string(),
        base_url: srv_a.base_url(),
        tailnet_proxy: None,
        direct_internal_token: Some(token_a.to_string()),
    })
    .unwrap();

    let report_1 = client_b_to_a
        .sync_with_peer(
            &node_b.db,
            &node_b.cas,
            &node_b.clock,
            &PeerSyncOptions {
                local_device_id: node_b.device_id.clone(),
                local_device_name: node_b.device_name.clone(),
                local_mesh_port: DEFAULT_TAILSCALE_MESH_PORT,
                hydration_mode: HydrationMode::OnDemand,
                send_nudge: true,
                on_progress: None,
            },
        )
        .await
        .expect("cold pull B <- A");

    assert!(report_1.pulled_sessions >= 1);
    assert!(report_1.pulled_turns >= 2);
    assert!(report_1.downloaded_packs >= 1);
    assert!(report_1.nudged_peer);
    assert_eq!(nudge_count_a.load(Ordering::SeqCst), 1);
    assert_eq!(node_b.db.count_sessions(None).unwrap(), 2);

    // Native mirror chunks should NOT have been eagerly downloaded under OnDemand,
    // while plan.md user artifact IS cached locally.
    let alpha_sessions = node_b
        .db
        .list_all_sessions_raw()
        .unwrap()
        .into_iter()
        .find(|s| s.origin_conversation_id.as_deref() == Some("conv-alpha"))
        .expect("conv-alpha synced to B");
    assert_eq!(
        node_b.db.list_active_session_tags(alpha_sessions.session_id).unwrap(),
        vec!["tailscale".to_string()]
    );
    let heads = node_b.db.list_heads(alpha_sessions.session_id).unwrap();
    assert_eq!(heads.len(), 1);
    let snaps = node_b
        .db
        .list_snapshots_for_head(alpha_sessions.session_id, &heads[0].head_id, 10)
        .unwrap();
    let mirror_art = snaps[0]
        .artifacts
        .iter()
        .find(|a| a.artifact_kind == ArtifactKind::NativeMirror)
        .expect("native mirror metadata preserved");
    assert!(mirror_art
        .chunk_hashes
        .iter()
        .all(|ch| !node_b.cas.has_chunk(ch.as_str())));

    // 3. On-demand hydrate missing native mirror chunks directly from Node A.
    let (hydrated_count, hydrated_bytes) = client_b_to_a
        .hydrate_chunks(&node_b.db, &node_b.cas, &mirror_art.chunk_hashes)
        .await
        .expect("hydrate mirror chunks");
    assert_eq!(hydrated_count, mirror_art.chunk_hashes.len());
    assert!(hydrated_bytes > 0);
    assert!(mirror_art
        .chunk_hashes
        .iter()
        .all(|ch| node_b.cas.has_chunk(ch.as_str())));

    // 4. Incremental second sync must transfer 0 packs/chunks and 0 new events.
    let report_2 = client_b_to_a
        .sync_with_peer(
            &node_b.db,
            &node_b.cas,
            &node_b.clock,
            &PeerSyncOptions {
                local_device_id: node_b.device_id.clone(),
                local_device_name: node_b.device_name.clone(),
                local_mesh_port: DEFAULT_TAILSCALE_MESH_PORT,
                hydration_mode: HydrationMode::OnDemand,
                send_nudge: false,
                on_progress: None,
            },
        )
        .await
        .expect("incremental sync B <- A");
    assert_eq!(report_2.pulled_events, 0);
    assert_eq!(report_2.downloaded_packs, 0);
    assert_eq!(report_2.downloaded_chunks, 0);

    // 5. Shut down Node A, start Node B server, sync Node C <- Node B (transitive A -> B -> C!).
    srv_a.shutdown();
    let snap_b = node_b.snapshot();
    let srv_b = spawn_peer_sync_server(PeerSyncServerConfig {
        internal_token: token_b.to_string(),
        vault_provider: Arc::new(move || Ok(snap_b.clone())),
        on_nudge: None,
    })
    .await
    .expect("spawn server B");

    let client_c_to_b = TailscalePeerClient::new(TailscalePeerEndpoint {
        peer_id: "node-b".to_string(),
        peer_name: "Home Mac Studio".to_string(),
        base_url: srv_b.base_url(),
        tailnet_proxy: None,
        direct_internal_token: Some(token_b.to_string()),
    })
    .unwrap();

    let report_c = client_c_to_b
        .sync_with_peer(
            &node_c.db,
            &node_c.cas,
            &node_c.clock,
            &PeerSyncOptions {
                local_device_id: node_c.device_id.clone(),
                local_device_name: node_c.device_name.clone(),
                local_mesh_port: DEFAULT_TAILSCALE_MESH_PORT,
                hydration_mode: HydrationMode::Eager,
                send_nudge: false,
                on_progress: None,
            },
        )
        .await
        .expect("transitive sync C <- B");

    assert!(report_c.pulled_sessions >= 2);
    assert_eq!(node_c.db.count_sessions(None).unwrap(), 2);
    let c_convs: Vec<String> = node_c
        .db
        .list_all_sessions_raw()
        .unwrap()
        .into_iter()
        .filter_map(|s| s.origin_conversation_id)
        .collect();
    assert!(c_convs.contains(&"conv-alpha".to_string()));
    assert!(c_convs.contains(&"conv-beta".to_string()));

    srv_b.shutdown();

    // Clean up global tailnet proxy state test
    set_active_tailnet_proxy(Some(TailnetProxyConfig {
        proxy_addr: "127.0.0.1:54322".to_string(),
        proxy_secret: "secret-0123456789abcdef".to_string(),
        tunnel_private_remotes: true,
    }));
    set_active_tailnet_proxy(None);
}
