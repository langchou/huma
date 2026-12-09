//! Tailscale Peer-to-Peer Sync Client (incremental delta pull, wave-batched CAS hydration with
//! SHA-256 verification, lossless `apply_hwal_segment_with_cas`, on-demand mirror chunk hydration,
//! and bidirectional nudge).

use crate::mode_a::HydrationMode;
use crate::proxy::build_tailnet_reqwest_client;
use crate::tailscale::protocol::{
    decode_cas_batch_frames, tailscale_peer_remote_name, CasBatchItem, CasBatchRequest,
    CasItemKind, PeerDeltaResponse, PeerHelloResponse, PeerNudgeRequest, PeerSyncProgress,
    PeerSyncProgressCallback, PeerSyncReport, INTERNAL_TOKEN_HEADER,
};
use crate::{StorageError, StorageResult};
use chrono::Utc;
use huma_core::cas::{decode_hpack1, CasStore, LocalCasStore};
use huma_core::db::{LocalChunkRecord, RemoteObjectRecord, SyncCursorRecord, V2Database};
use huma_core::hlc::{Hlc, HlcClock};
use huma_core::ids::ContentHash;
use huma_core::model::{HwalSegment, SnapshotObject, TurnObject};
use huma_core::traits::PackEntryKind;
use std::collections::HashSet;
use std::time::Duration;

const CAS_FETCH_WAVE_ITEMS: usize = 64;

/// Target endpoint and transport options for talking to a Huma Tailscale peer.
#[derive(Clone)]
pub struct TailscalePeerEndpoint {
    /// Stable Tailscale peer ID (or synthetic ID in tests).
    pub peer_id: String,
    /// Human-readable display name (hostname or Huma device name).
    pub peer_name: String,
    /// Base URL on the Tailnet (e.g. `http://100.64.0.11:24862`) or loopback in tests.
    pub base_url: String,
    /// Optional embedded `huma-tsnet` local forward proxy `(proxy_addr, proxy_secret)`.
    /// When `None`, connects directly (used in local unit/integration tests).
    pub tailnet_proxy: Option<(String, String)>,
    /// Optional internal token header (used only when calling loopback PeerSyncServer directly in tests).
    pub direct_internal_token: Option<String>,
}

/// Options controlling a [`TailscalePeerClient::sync_with_peer`] execution.
#[derive(Clone)]
pub struct PeerSyncOptions {
    pub local_device_id: String,
    pub local_device_name: String,
    pub local_mesh_port: u16,
    pub hydration_mode: HydrationMode,
    /// When `true`, sends `POST /v1/huma/sync/nudge` after pulling so the remote peer pulls our
    /// local changes in reverse (completing bidirectional sync).
    pub send_nudge: bool,
    pub on_progress: Option<PeerSyncProgressCallback>,
}

pub struct TailscalePeerClient {
    http: reqwest::Client,
    endpoint: TailscalePeerEndpoint,
}

impl TailscalePeerClient {
    pub fn new(endpoint: TailscalePeerEndpoint) -> StorageResult<Self> {
        let http = match &endpoint.tailnet_proxy {
            Some((proxy_addr, proxy_secret)) => {
                build_tailnet_reqwest_client(proxy_addr, proxy_secret, Duration::from_secs(90))
                    .map_err(|e| {
                        StorageError::Transport(format!("build tailnet HTTP client failed: {e}"))
                    })?
            }
            None => reqwest::Client::builder()
                .user_agent("huma-v2/2.0")
                .connect_timeout(Duration::from_secs(10))
                .timeout(Duration::from_secs(90))
                .no_proxy()
                .build()
                .map_err(|e| {
                    StorageError::Transport(format!("build direct peer HTTP client failed: {e}"))
                })?,
        };
        Ok(Self { http, endpoint })
    }

    fn apply_headers(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        if let Some(ref tok) = self.endpoint.direct_internal_token {
            req.header(INTERNAL_TOKEN_HEADER, tok)
        } else {
            req
        }
    }

    fn url(&self, path: &str) -> String {
        format!(
            "{}/{}",
            self.endpoint.base_url.trim_end_matches('/'),
            path.trim_start_matches('/')
        )
    }

    /// Probes `GET /v1/huma/hello` on the peer.
    pub async fn hello(&self) -> StorageResult<PeerHelloResponse> {
        let resp = self
            .apply_headers(self.http.get(self.url("/v1/huma/hello")))
            .send()
            .await
            .map_err(|e| StorageError::Transport(format!("peer hello failed: {e}")))?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(map_peer_http_error(status, &body, "peer hello"));
        }
        resp.json::<PeerHelloResponse>()
            .await
            .map_err(|e| StorageError::Serialization(format!("decode peer hello failed: {e}")))
    }

    /// Fetches incremental delta manifest (`GET /v1/huma/sync/delta`).
    pub async fn fetch_delta(&self, after_hlc: Option<&str>) -> StorageResult<PeerDeltaResponse> {
        let mut req = self.http.get(self.url("/v1/huma/sync/delta"));
        if let Some(hlc) = after_hlc.filter(|s| !s.trim().is_empty()) {
            req = req.query(&[("after_hlc", hlc)]);
        }
        let resp = self
            .apply_headers(req)
            .send()
            .await
            .map_err(|e| StorageError::Transport(format!("peer delta request failed: {e}")))?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(map_peer_http_error(status, &body, "peer delta"));
        }
        resp.json::<PeerDeltaResponse>()
            .await
            .map_err(|e| StorageError::Serialization(format!("decode peer delta failed: {e}")))
    }

    /// Fetches a batch of immutable CAS objects (`POST /v1/huma/cas/batch`) in `HCBAT1` framing.
    pub async fn fetch_cas_batch(
        &self,
        packs: &[ContentHash],
        chunks: &[ContentHash],
    ) -> StorageResult<(Vec<CasBatchItem>, u64)> {
        if packs.is_empty() && chunks.is_empty() {
            return Ok((Vec::new(), 0));
        }
        let body = CasBatchRequest {
            packs: packs.to_vec(),
            chunks: chunks.to_vec(),
        };
        let resp = self
            .apply_headers(self.http.post(self.url("/v1/huma/cas/batch")).json(&body))
            .send()
            .await
            .map_err(|e| StorageError::Transport(format!("peer CAS batch failed: {e}")))?;
        let status = resp.status();
        if !status.is_success() {
            let err_body = resp.text().await.unwrap_or_default();
            return Err(map_peer_http_error(status, &err_body, "peer CAS batch"));
        }
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| StorageError::Transport(format!("read peer CAS batch body failed: {e}")))?;
        let wire_len = bytes.len() as u64;
        let items = decode_cas_batch_frames(&bytes)?;
        Ok((items, wire_len))
    }

    /// Sends a lightweight bidirectional sync nudge (`POST /v1/huma/sync/nudge`).
    pub async fn send_nudge(&self, req: &PeerNudgeRequest) -> StorageResult<bool> {
        let resp = self
            .apply_headers(self.http.post(self.url("/v1/huma/sync/nudge")).json(req))
            .send()
            .await
            .map_err(|e| StorageError::Transport(format!("peer nudge failed: {e}")))?;
        if !resp.status().is_success() {
            return Ok(false);
        }
        Ok(true)
    }

    /// Hydrates specific missing FastCDC chunks directly from this Tailscale peer (used for
    /// on-demand restoration of native binary mirrors synced over Tailscale).
    pub async fn hydrate_chunks(
        &self,
        db: &V2Database,
        cas: &LocalCasStore,
        chunk_hashes: &[ContentHash],
    ) -> StorageResult<(usize, u64)> {
        let missing: Vec<ContentHash> = chunk_hashes
            .iter()
            .filter(|h| !cas.has_chunk(h.as_str()))
            .cloned()
            .collect();
        if missing.is_empty() {
            return Ok((0, 0));
        }

        let mut downloaded_chunks = 0usize;
        let mut downloaded_bytes = 0u64;
        let now_iso = Utc::now().to_rfc3339();

        for slice in missing.chunks(CAS_FETCH_WAVE_ITEMS) {
            let (items, wire_len) = self.fetch_cas_batch(&[], slice).await?;
            downloaded_bytes += wire_len;
            for item in items {
                if item.kind != CasItemKind::Chunk {
                    continue;
                }
                let receipt = cas.put_chunk_wire(item.hash.as_str(), &item.wire_bytes)?;
                db.upsert_local_chunk(&LocalChunkRecord {
                    chunk_hash: receipt.chunk_hash,
                    raw_bytes: receipt.raw_bytes,
                    wire_bytes: receipt.wire_bytes,
                    cached_locally: true,
                    last_accessed_at: now_iso.clone(),
                    created_at: now_iso.clone(),
                })?;
                downloaded_chunks += 1;
            }
        }

        Ok((downloaded_chunks, downloaded_bytes))
    }

    /// Executes incremental pull from this Tailscale peer into `(db, cas, clock)` and optionally
    /// nudges the remote peer to pull our changes in reverse.
    pub async fn sync_with_peer(
        &self,
        db: &V2Database,
        cas: &LocalCasStore,
        clock: &HlcClock,
        options: &PeerSyncOptions,
    ) -> StorageResult<PeerSyncReport> {
        let emit = |progress: PeerSyncProgress| {
            if let Some(cb) = &options.on_progress {
                cb(progress);
            }
        };

        emit(PeerSyncProgress {
            peer_id: self.endpoint.peer_id.clone(),
            peer_name: self.endpoint.peer_name.clone(),
            stage: "fetching-delta".to_string(),
            ..Default::default()
        });

        let hello = self.hello().await?;
        let peer_device_id = hello.device_id.clone();
        if peer_device_id.trim() == options.local_device_id.trim() {
            return Err(StorageError::InvalidConfig(
                "refusing to peer-sync with self device_id".to_string(),
            ));
        }

        let remote_name = tailscale_peer_remote_name(&peer_device_id);
        let existing_cursor = db
            .get_sync_cursor(&remote_name, "writer_wal", &peer_device_id)?
            .map(|c| c.cursor_value);

        let delta = self.fetch_delta(existing_cursor.as_deref()).await?;

        // Deduplicate all required packs and chunks against LocalCasStore.
        let mut missing_packs: Vec<ContentHash> = Vec::new();
        let mut seen_packs: HashSet<ContentHash> = HashSet::new();
        for ph in delta
            .pack_hashes
            .iter()
            .chain(delta.extra_pack_hashes.iter())
        {
            if seen_packs.insert(ph.clone()) && !cas.has_pack(ph.as_str()) {
                missing_packs.push(ph.clone());
            }
        }

        let mut missing_chunks: Vec<ContentHash> = Vec::new();
        let mut seen_chunks: HashSet<ContentHash> = HashSet::new();
        for ch in &delta.eager_chunks {
            if seen_chunks.insert(ch.clone()) && !cas.has_chunk(ch.as_str()) {
                missing_chunks.push(ch.clone());
            }
        }
        if options.hydration_mode == HydrationMode::Eager {
            for ch in &delta.mirror_chunks {
                if seen_chunks.insert(ch.clone()) && !cas.has_chunk(ch.as_str()) {
                    missing_chunks.push(ch.clone());
                }
            }
        }

        let total_objects = missing_packs.len() + missing_chunks.len();
        let mut completed_objects = 0usize;
        let mut downloaded_packs = 0usize;
        let mut downloaded_chunks = 0usize;
        let mut downloaded_bytes = 0u64;
        let now_iso = Utc::now().to_rfc3339();

        // Fetch missing packs in bounded waves with cryptographic SHA-256 verification.
        for pack_wave in missing_packs.chunks(CAS_FETCH_WAVE_ITEMS) {
            emit(PeerSyncProgress {
                peer_id: self.endpoint.peer_id.clone(),
                peer_name: self.endpoint.peer_name.clone(),
                stage: "downloading-cas".to_string(),
                completed_objects,
                total_objects,
                downloaded_bytes,
                ..Default::default()
            });
            let (items, wire_len) = self.fetch_cas_batch(pack_wave, &[]).await?;
            downloaded_bytes += wire_len;
            for item in items {
                if item.kind != CasItemKind::Pack {
                    continue;
                }
                cas.put_pack_wire(item.hash.as_str(), &item.wire_bytes)?;
                downloaded_packs += 1;
                completed_objects += 1;
            }
        }

        // Fetch missing eager (or Eager-mode mirror) chunks in bounded waves.
        for chunk_wave in missing_chunks.chunks(CAS_FETCH_WAVE_ITEMS) {
            emit(PeerSyncProgress {
                peer_id: self.endpoint.peer_id.clone(),
                peer_name: self.endpoint.peer_name.clone(),
                stage: "downloading-cas".to_string(),
                completed_objects,
                total_objects,
                downloaded_bytes,
                ..Default::default()
            });
            let (items, wire_len) = self.fetch_cas_batch(&[], chunk_wave).await?;
            downloaded_bytes += wire_len;
            for item in items {
                if item.kind != CasItemKind::Chunk {
                    continue;
                }
                let receipt = cas.put_chunk_wire(item.hash.as_str(), &item.wire_bytes)?;
                db.upsert_local_chunk(&LocalChunkRecord {
                    chunk_hash: receipt.chunk_hash,
                    raw_bytes: receipt.raw_bytes,
                    wire_bytes: receipt.wire_bytes,
                    cached_locally: true,
                    last_accessed_at: now_iso.clone(),
                    created_at: now_iso.clone(),
                })?;
                downloaded_chunks += 1;
                completed_objects += 1;
            }
        }

        emit(PeerSyncProgress {
            peer_id: self.endpoint.peer_id.clone(),
            peer_name: self.endpoint.peer_name.clone(),
            stage: "applying".to_string(),
            completed_objects,
            total_objects,
            downloaded_bytes,
            pulled_events: delta.events.len(),
            ..Default::default()
        });

        let mut pulled_events = 0usize;
        let mut pulled_sessions = 0usize;
        let mut pulled_turns = 0usize;

        if !delta.events.is_empty() {
            let segment = HwalSegment::new(peer_device_id.clone(), delta.events.clone())?;
            let apply_report =
                huma_core::wal::apply_hwal_segment_with_cas(db, &segment, clock, Some(cas))?;
            pulled_events = apply_report.events_processed;
            pulled_sessions = apply_report.sessions_upserted;
            pulled_turns = apply_report.turns_indexed_from_packs;
        }

        // Index any historical extra turn packs (preserved across local snapshot coalescing).
        for extra_pack in &delta.extra_pack_hashes {
            if let Some(wire) = cas.read_pack_wire(extra_pack.as_str())? {
                if let Ok((_, entries)) = decode_hpack1(&wire, Some(extra_pack)) {
                    for entry in entries {
                        match entry.kind {
                            PackEntryKind::TurnObject => {
                                if let Ok(mut turn) =
                                    serde_json::from_slice::<TurnObject>(&entry.payload)
                                {
                                    turn.pack_hash = Some(extra_pack.clone());
                                    if db.insert_turn(&turn).unwrap_or(false) {
                                        pulled_turns += 1;
                                    }
                                }
                            }
                            PackEntryKind::SnapshotObject => {
                                if let Ok(mut snap) =
                                    serde_json::from_slice::<SnapshotObject>(&entry.payload)
                                {
                                    snap.pack_hash = Some(extra_pack.clone());
                                    let _ = db.insert_snapshot(&snap);
                                }
                            }
                            PackEntryKind::SynthesizeNote => {}
                        }
                    }
                }
            }
        }

        // Record remote mirror chunks for later on-demand Tailscale peer hydration.
        for mirror_ch in &delta.mirror_chunks {
            let _ = db.upsert_remote_object(&RemoteObjectRecord::standalone(
                remote_name.clone(),
                "chunk",
                mirror_ch.as_str(),
                0,
                now_iso.clone(),
            ));
            if !cas.has_chunk(mirror_ch.as_str()) {
                let _ = db.upsert_local_chunk(&LocalChunkRecord {
                    chunk_hash: mirror_ch.clone(),
                    raw_bytes: 0,
                    wire_bytes: 0,
                    cached_locally: false,
                    last_accessed_at: now_iso.clone(),
                    created_at: now_iso.clone(),
                });
            }
        }

        // Persist monotonic cursor for incremental follow-up syncs.
        if let Some(ref latest) = delta.server_latest_hlc {
            if latest.parse::<Hlc>().is_ok() {
                db.upsert_sync_cursor(&SyncCursorRecord {
                    remote_name: remote_name.clone(),
                    scope_type: "writer_wal".to_string(),
                    scope_key: peer_device_id.clone(),
                    cursor_value: latest.clone(),
                    updated_at: now_iso.clone(),
                })?;
            }
        }

        let mut nudged_peer = false;
        if options.send_nudge {
            emit(PeerSyncProgress {
                peer_id: self.endpoint.peer_id.clone(),
                peer_name: self.endpoint.peer_name.clone(),
                stage: "nudging".to_string(),
                completed_objects,
                total_objects,
                downloaded_bytes,
                pulled_events,
                pulled_sessions,
                pulled_turns,
            });
            let local_latest_hlc = db.max_vault_hlc()?.map(|h| h.encode());
            let nudge_req = PeerNudgeRequest {
                device_id: options.local_device_id.clone(),
                device_name: options.local_device_name.clone(),
                mesh_port: options.local_mesh_port,
                latest_hlc: local_latest_hlc,
            };
            nudged_peer = self.send_nudge(&nudge_req).await.unwrap_or(false);
        }

        Ok(PeerSyncReport {
            peer_id: self.endpoint.peer_id.clone(),
            peer_name: self.endpoint.peer_name.clone(),
            peer_device_id,
            pulled_events,
            pulled_sessions,
            pulled_turns,
            downloaded_packs,
            downloaded_chunks,
            downloaded_bytes,
            nudged_peer,
            server_latest_hlc: delta.server_latest_hlc,
        })
    }
}

fn map_peer_http_error(status: reqwest::StatusCode, body: &str, op: &str) -> StorageError {
    let snippet: String = body.trim().chars().take(240).collect();
    if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
        StorageError::Auth(format!("{op} rejected (HTTP {}): {snippet}", status.as_u16()))
    } else {
        StorageError::Transport(format!(
            "{op} failed (HTTP {}): {snippet}",
            status.as_u16()
        ))
    }
}
