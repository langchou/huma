//! Loopback-only Hyper HTTP/1.1 Peer Sync Server behind `huma-tsnet`'s WhoIs reverse proxy.
//!
//! All endpoints are strictly read-only (`GET /v1/huma/hello`, `GET /v1/huma/sync/delta`,
//! `POST /v1/huma/cas/batch`) plus a harmless rate-limited `POST /v1/huma/sync/nudge` trigger.
//! Every request must carry the per-launch `X-Huma-Internal-Token` injected by `huma-tsnet`
//! after verifying Tailscale `WhoIs` same-owner identity.

use crate::tailscale::export::export_peer_delta;
use crate::tailscale::protocol::{
    encode_cas_batch_frames, CasBatchItem, CasBatchRequest, CasItemKind, PeerHelloResponse,
    PeerNudgeRequest, PeerNudgeResponse, VerifiedPeerContext, INTERNAL_TOKEN_HEADER,
    PEER_PROTOCOL_VERSION, VERIFIED_HOST_HEADER, VERIFIED_IP_HEADER, VERIFIED_LOGIN_HEADER,
    VERIFIED_NODE_ID_HEADER,
};
use crate::{StorageError, StorageResult};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use huma_core::cas::LocalCasStore;
use huma_core::db::V2Database;
use huma_core::hlc::Hlc;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::oneshot;

const MAX_REQUEST_BODY_BYTES: usize = 2 * 1024 * 1024;
const MAX_CAS_BATCH_REQUEST_ITEMS: usize = 512;

/// Snapshot of live local vault handles resolved dynamically per request.
#[derive(Clone)]
pub struct PeerVaultSnapshot {
    pub db: Arc<V2Database>,
    pub cas: Arc<LocalCasStore>,
    pub device_id: String,
    pub device_name: String,
    pub huma_version: String,
}

pub type PeerVaultProvider = Arc<dyn Fn() -> StorageResult<PeerVaultSnapshot> + Send + Sync>;
pub type PeerNudgeCallback = Arc<dyn Fn(VerifiedPeerContext, PeerNudgeRequest) + Send + Sync>;

pub struct PeerSyncServerConfig {
    pub internal_token: String,
    pub vault_provider: PeerVaultProvider,
    pub on_nudge: Option<PeerNudgeCallback>,
}

/// Running loopback-only Peer Sync HTTP server handle. Dropping stops the accept loop cleanly.
pub struct PeerSyncServerHandle {
    addr: SocketAddr,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl PeerSyncServerHandle {
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

impl Drop for PeerSyncServerHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

struct ServerState {
    internal_token: Vec<u8>,
    vault_provider: PeerVaultProvider,
    on_nudge: Option<PeerNudgeCallback>,
}

/// Binds a loopback-only (`127.0.0.1:0`) HTTP/1.1 Peer Sync server on the active Tokio runtime.
pub async fn spawn_peer_sync_server(
    config: PeerSyncServerConfig,
) -> StorageResult<PeerSyncServerHandle> {
    if config.internal_token.trim().len() < 16 {
        return Err(StorageError::InvalidConfig(
            "peer sync internal_token must be at least 16 chars".to_string(),
        ));
    }

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();

    let state = Arc::new(ServerState {
        internal_token: config.internal_token.into_bytes(),
        vault_provider: config.vault_provider,
        on_nudge: config.on_nudge,
    });

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut shutdown_rx => {
                    break;
                }
                accept_res = listener.accept() => {
                    let Ok((stream, _peer_addr)) = accept_res else {
                        break;
                    };
                    let io = TokioIo::new(stream);
                    let state_clone = Arc::clone(&state);
                    tokio::spawn(async move {
                        let service = service_fn(move |req: Request<Incoming>| {
                            let st = Arc::clone(&state_clone);
                            async move { Ok::<_, std::convert::Infallible>(handle_request(req, st).await) }
                        });
                        let _ = http1::Builder::new()
                            .keep_alive(true)
                            .serve_connection(io, service)
                            .await;
                    });
                }
            }
        }
    });

    Ok(PeerSyncServerHandle {
        addr,
        shutdown_tx: Some(shutdown_tx),
    })
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn extract_verified_peer(req: &Request<Incoming>) -> VerifiedPeerContext {
    let header_str = |name: &str| -> String {
        req.headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    };
    VerifiedPeerContext {
        node_id: header_str(VERIFIED_NODE_ID_HEADER),
        hostname: header_str(VERIFIED_HOST_HEADER),
        ip: header_str(VERIFIED_IP_HEADER),
        login_name: header_str(VERIFIED_LOGIN_HEADER),
    }
}

fn json_response(status: StatusCode, payload: &impl serde::Serialize) -> Response<Full<Bytes>> {
    let body = serde_json::to_vec(payload).unwrap_or_else(|_| b"{}".to_vec());
    Response::builder()
        .status(status)
        .header("content-type", "application/json; charset=utf-8")
        .body(Full::new(Bytes::from(body)))
        .expect("valid HTTP response")
}

fn error_response(status: StatusCode, message: &str) -> Response<Full<Bytes>> {
    json_response(status, &serde_json::json!({ "error": message }))
}

async fn read_bounded_body(req: Request<Incoming>) -> Result<Vec<u8>, Response<Full<Bytes>>> {
    let collected = req
        .into_body()
        .collect()
        .await
        .map_err(|e| error_response(StatusCode::BAD_REQUEST, &format!("read body failed: {e}")))?;
    let bytes = collected.to_bytes();
    if bytes.len() > MAX_REQUEST_BODY_BYTES {
        return Err(error_response(
            StatusCode::PAYLOAD_TOO_LARGE,
            "request body exceeds limit",
        ));
    }
    Ok(bytes.to_vec())
}

fn parse_after_hlc_query(query: Option<&str>) -> Result<Option<Hlc>, String> {
    let Some(q) = query else {
        return Ok(None);
    };
    for (k, v) in url::form_urlencoded::parse(q.as_bytes()) {
        if k == "after_hlc" {
            let trimmed = v.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            return trimmed
                .parse::<Hlc>()
                .map(Some)
                .map_err(|e| format!("invalid after_hlc '{trimmed}': {e}"));
        }
    }
    Ok(None)
}

async fn handle_request(req: Request<Incoming>, state: Arc<ServerState>) -> Response<Full<Bytes>> {
    // 1. Authenticate internal token injected by `huma-tsnet` after Tailscale WhoIs check.
    let provided = req
        .headers()
        .get(INTERNAL_TOKEN_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::as_bytes)
        .unwrap_or(&[]);
    if !constant_time_eq(provided, &state.internal_token) {
        return error_response(StatusCode::UNAUTHORIZED, "unauthorized peer backend call");
    }

    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let query = req.uri().query().map(ToString::to_string);
    let verified_peer = extract_verified_peer(&req);

    match (method, path.as_str()) {
        (Method::GET, "/v1/huma/hello") => {
            let provider = Arc::clone(&state.vault_provider);
            let res = tokio::task::spawn_blocking(move || -> StorageResult<PeerHelloResponse> {
                let vault = provider()?;
                let session_count = vault.db.count_sessions(None)?;
                let head_count = vault.db.count_heads()?;
                let latest_hlc = vault.db.max_vault_hlc()?.map(|h| h.encode());
                Ok(PeerHelloResponse {
                    protocol_version: PEER_PROTOCOL_VERSION,
                    device_id: vault.device_id,
                    device_name: vault.device_name,
                    huma_version: vault.huma_version,
                    session_count,
                    head_count,
                    latest_hlc,
                })
            })
            .await;

            match res {
                Ok(Ok(hello)) => json_response(StatusCode::OK, &hello),
                Ok(Err(e)) => error_response(StatusCode::SERVICE_UNAVAILABLE, &e.to_string()),
                Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
            }
        }

        (Method::GET, "/v1/huma/sync/delta") => {
            let after_hlc = match parse_after_hlc_query(query.as_deref()) {
                Ok(h) => h,
                Err(msg) => return error_response(StatusCode::BAD_REQUEST, &msg),
            };
            let provider = Arc::clone(&state.vault_provider);
            let res = tokio::task::spawn_blocking(move || {
                let vault = provider()?;
                export_peer_delta(&vault.db, &vault.cas, &vault.device_id, after_hlc)
            })
            .await;

            match res {
                Ok(Ok(delta)) => json_response(StatusCode::OK, &delta),
                Ok(Err(e)) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
                Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
            }
        }

        (Method::POST, "/v1/huma/cas/batch") => {
            let body = match read_bounded_body(req).await {
                Ok(b) => b,
                Err(resp) => return resp,
            };
            let batch_req: CasBatchRequest = match serde_json::from_slice(&body) {
                Ok(r) => r,
                Err(e) => {
                    return error_response(
                        StatusCode::BAD_REQUEST,
                        &format!("invalid CasBatchRequest JSON: {e}"),
                    );
                }
            };
            if batch_req.packs.len() + batch_req.chunks.len() > MAX_CAS_BATCH_REQUEST_ITEMS {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "CAS batch request exceeds item limit",
                );
            }

            let provider = Arc::clone(&state.vault_provider);
            let res = tokio::task::spawn_blocking(move || -> StorageResult<Vec<u8>> {
                let vault = provider()?;
                let mut items = Vec::with_capacity(batch_req.packs.len() + batch_req.chunks.len());
                for pack_hash in &batch_req.packs {
                    if let Some(wire) = vault.cas.read_pack_wire(pack_hash.as_str())? {
                        items.push(CasBatchItem {
                            kind: CasItemKind::Pack,
                            hash: pack_hash.clone(),
                            wire_bytes: wire,
                        });
                    }
                }
                for chunk_hash in &batch_req.chunks {
                    if let Some(wire) = vault.cas.read_chunk_wire(chunk_hash.as_str())? {
                        items.push(CasBatchItem {
                            kind: CasItemKind::Chunk,
                            hash: chunk_hash.clone(),
                            wire_bytes: wire,
                        });
                    }
                }
                encode_cas_batch_frames(&items)
            })
            .await;

            match res {
                Ok(Ok(payload)) => Response::builder()
                    .status(StatusCode::OK)
                    .header("content-type", "application/octet-stream")
                    .body(Full::new(Bytes::from(payload)))
                    .expect("valid HTTP response"),
                Ok(Err(e)) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
                Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
            }
        }

        (Method::POST, "/v1/huma/sync/nudge") => {
            let body = match read_bounded_body(req).await {
                Ok(b) => b,
                Err(resp) => return resp,
            };
            let nudge: PeerNudgeRequest = match serde_json::from_slice(&body) {
                Ok(r) => r,
                Err(e) => {
                    return error_response(
                        StatusCode::BAD_REQUEST,
                        &format!("invalid PeerNudgeRequest JSON: {e}"),
                    );
                }
            };
            if let Some(cb) = &state.on_nudge {
                cb(verified_peer, nudge);
            }
            json_response(StatusCode::OK, &PeerNudgeResponse { accepted: true })
        }

        _ => error_response(StatusCode::NOT_FOUND, "not found"),
    }
}
