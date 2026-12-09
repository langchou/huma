//! Embedded Tailscale (`huma-tsnet`) lifecycle manager, peer discovery, direct P2P sync
//! orchestration, and dynamic Tailnet tunneling for private WebDAV/S3 remotes.

use crate::config::{
    load_credentials, now_iso_string, read_json_object, save_credentials, write_json_atomic,
};
use crate::engine::V2Engine;
use crate::error::{IpcError, IpcResult};
use crate::paths::{find_binary_in_path, is_executable_file, HumaPaths};
use crate::remotes::open_browser_url;
use crate::sync_service::append_sync_log;
use crate::types::{
    HydrateHeadResult, SyncPulledEvent, TailscaleConnectRequest, TailscalePeerNode,
    TailscaleSelfNode, TailscaleSettings, TailscaleSettingsPatch, TailscaleStatusReport,
    TailscaleSyncPeersResult,
};
use huma_core::cas::CasStore;
use huma_core::ids::{ContentHash, HeadId, SessionId};
use huma_storage::mode_a::HydrationMode;
use huma_storage::proxy::{
    apply_proxy_env_to_tokio_command, set_active_tailnet_proxy, TailnetProxyConfig,
};
use huma_storage::tailscale::{
    spawn_peer_sync_server, PeerNudgeRequest, PeerSyncOptions, PeerSyncProgress, PeerSyncReport,
    PeerSyncServerConfig, PeerSyncServerHandle, PeerVaultSnapshot, TailscalePeerClient,
    TailscalePeerEndpoint, VerifiedPeerContext, DEFAULT_TAILSCALE_MESH_PORT,
};
use huma_storage::StorageError;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::str::FromStr;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex as AsyncMutex, RwLock};
use tokio::task::JoinHandle;
use url::Url;

pub type TailscaleStateCallback = Arc<dyn Fn(TailscaleStatusReport) + Send + Sync>;
pub type TailscaleProgressCallback = Arc<dyn Fn(PeerSyncProgress) + Send + Sync>;
pub type TailscalePulledCallback = Arc<dyn Fn(SyncPulledEvent) + Send + Sync>;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SidecarReadyMessage {
    ready: bool,
    control_addr: String,
    proxy_addr: String,
    mesh_port: u16,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SidecarInitConfig {
    state_dir: String,
    hostname: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    control_url: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    auth_key: String,
    control_token: String,
    proxy_secret: String,
    peer_backend_url: String,
    peer_backend_token: String,
    mesh_port: u16,
    allow_peer_inbound: bool,
    auto_up: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SidecarStatusResponse {
    backend_state: String,
    #[serde(default)]
    auth_url: Option<String>,
    #[serde(default)]
    last_error: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    hostname: String,
    #[serde(default)]
    #[allow(dead_code)]
    control_url: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    mesh_port: u16,
    #[serde(default)]
    #[allow(dead_code)]
    allow_peer_inbound: bool,
    #[serde(default)]
    health: Vec<String>,
    #[serde(default)]
    self_node: Option<TailscaleSelfNode>,
    #[serde(default)]
    peers: Vec<SidecarPeerNode>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SidecarPeerNode {
    id: String,
    hostname: String,
    dns_name: String,
    #[serde(default)]
    tailscale_ips: Vec<String>,
    online: bool,
    same_user: bool,
    #[serde(default)]
    os: Option<String>,
    #[serde(default)]
    cur_addr: Option<String>,
    #[serde(default)]
    relay: Option<String>,
    connection_kind: String,
    #[serde(default)]
    last_seen: Option<String>,
    is_huma_peer: bool,
    #[serde(default)]
    huma_device_id: Option<String>,
    #[serde(default)]
    huma_device_name: Option<String>,
    #[serde(default)]
    huma_version: Option<String>,
    #[serde(default)]
    huma_session_count: Option<u64>,
    #[serde(default)]
    huma_head_count: Option<u64>,
    #[serde(default)]
    huma_latest_hlc: Option<String>,
    #[serde(default)]
    latency_ms: Option<i64>,
    #[serde(default)]
    probe_error: Option<String>,
}

struct RunningSidecar {
    child: Child,
    /// Kept open for the lifetime of `huma-tsnet`; closing EOF triggers clean watchdog exit.
    _stdin_keepalive: ChildStdin,
    control_addr: String,
    control_token: String,
    proxy_addr: String,
    proxy_secret: String,
    mesh_port: u16,
    peer_server: PeerSyncServerHandle,
    watcher_task: Option<JoinHandle<()>>,
}

#[derive(Default)]
struct ServiceRuntimeState {
    sidecar: Option<RunningSidecar>,
    last_status: Option<SidecarStatusResponse>,
    last_error: Option<String>,
    last_sync_at: Option<String>,
    peer_last_synced: HashMap<String, String>,
    syncing_peer_id: Option<String>,
    opened_auth_url: Option<String>,
    initial_probe_done: bool,
}

pub struct TailscaleService {
    paths: HumaPaths,
    resource_dir: Option<PathBuf>,
    engine: Arc<V2Engine>,
    http: reqwest::Client,
    state: RwLock<ServiceRuntimeState>,
    lifecycle_lock: AsyncMutex<()>,
    sync_lock: AsyncMutex<()>,
    on_state_change: StdMutex<Option<TailscaleStateCallback>>,
    on_progress: StdMutex<Option<TailscaleProgressCallback>>,
    on_pulled: StdMutex<Option<TailscalePulledCallback>>,
}

impl TailscaleService {
    pub fn new(paths: HumaPaths, resource_dir: Option<PathBuf>, engine: Arc<V2Engine>) -> Self {
        let http = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(30))
            .build()
            .expect("loopback reqwest client");
        Self {
            paths,
            resource_dir,
            engine,
            http,
            state: RwLock::new(ServiceRuntimeState::default()),
            lifecycle_lock: AsyncMutex::new(()),
            sync_lock: AsyncMutex::new(()),
            on_state_change: StdMutex::new(None),
            on_progress: StdMutex::new(None),
            on_pulled: StdMutex::new(None),
        }
    }

    pub fn set_state_change_callback(&self, cb: TailscaleStateCallback) {
        if let Ok(mut guard) = self.on_state_change.lock() {
            *guard = Some(cb);
        }
    }

    pub fn set_progress_callback(&self, cb: TailscaleProgressCallback) {
        if let Ok(mut guard) = self.on_progress.lock() {
            *guard = Some(cb);
        }
    }

    pub fn set_pulled_callback(&self, cb: TailscalePulledCallback) {
        if let Ok(mut guard) = self.on_pulled.lock() {
            *guard = Some(cb);
        }
    }

    fn emit_state(&self, report: &TailscaleStatusReport) {
        let cb = self
            .on_state_change
            .lock()
            .ok()
            .and_then(|g| g.clone());
        if let Some(cb) = cb {
            cb(report.clone());
        }
    }

    fn emit_progress(&self, progress: PeerSyncProgress) {
        let cb = self.on_progress.lock().ok().and_then(|g| g.clone());
        if let Some(cb) = cb {
            cb(progress);
        }
    }

    fn emit_pulled(&self, event: SyncPulledEvent) {
        let cb = self.on_pulled.lock().ok().and_then(|g| g.clone());
        if let Some(cb) = cb {
            cb(event);
        }
    }

    fn resolve_hostname(&self, configured: &str) -> String {
        let trimmed = configured.trim();
        if !trimmed.is_empty() {
            return sanitize_tailscale_hostname(trimmed);
        }
        let device_name = read_json_object(&self.paths.config_path)
            .ok()
            .and_then(|root| {
                root.get("deviceName")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
            })
            .unwrap_or_else(|| self.engine.resolve_device_id());
        sanitize_tailscale_hostname(&device_name)
    }

    fn resolve_device_name(&self) -> String {
        read_json_object(&self.paths.config_path)
            .ok()
            .and_then(|root| {
                root.get("deviceName")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
            })
            .unwrap_or_else(|| self.engine.resolve_device_id())
    }

    pub async fn status(&self) -> TailscaleStatusReport {
        // Attempt live status refresh from running sidecar without blocking lifecycle mutations.
        let control_info = {
            let st = self.state.read().await;
            st.sidecar
                .as_ref()
                .map(|s| (s.control_addr.clone(), s.control_token.clone()))
        };

        if let Some((addr, token)) = control_info {
            if let Ok(live) = self.fetch_sidecar_status(&addr, &token).await {
                let mut st = self.state.write().await;
                if live.backend_state == "Running" {
                    st.last_error = None;
                } else if let Some(ref err) = live.last_error {
                    if !err.trim().is_empty() {
                        st.last_error = Some(err.clone());
                    }
                }
                st.last_status = Some(live);
            }
        }

        self.build_status_report().await
    }

    async fn build_status_report(&self) -> TailscaleStatusReport {
        let sidecar_path = resolve_tsnet_binary_path(self.resource_dir.as_deref());
        let settings = load_tailscale_settings(&self.paths);
        let has_saved_auth_key = load_credentials(&self.paths)
            .ok()
            .and_then(|c| c.tailscale_auth_key)
            .is_some_and(|k| !k.trim().is_empty());

        let st = self.state.read().await;
        let syncing_peer_id = st.syncing_peer_id.clone();

        if let Some(ref live) = st.last_status {
            let peers = live
                .peers
                .iter()
                .map(|p| TailscalePeerNode {
                    id: p.id.clone(),
                    hostname: p.hostname.clone(),
                    dns_name: p.dns_name.clone(),
                    tailscale_ips: p.tailscale_ips.clone(),
                    online: p.online,
                    same_user: p.same_user,
                    os: p.os.clone(),
                    cur_addr: p.cur_addr.clone(),
                    relay: p.relay.clone(),
                    connection_kind: p.connection_kind.clone(),
                    last_seen: p.last_seen.clone(),
                    is_huma_peer: p.is_huma_peer,
                    huma_device_id: p.huma_device_id.clone(),
                    huma_device_name: p.huma_device_name.clone(),
                    huma_version: p.huma_version.clone(),
                    huma_session_count: p.huma_session_count,
                    huma_head_count: p.huma_head_count,
                    huma_latest_hlc: p.huma_latest_hlc.clone(),
                    latency_ms: p.latency_ms,
                    probe_error: p.probe_error.clone(),
                    last_synced_at: st.peer_last_synced.get(&p.id).cloned(),
                    syncing: syncing_peer_id.as_deref() == Some(p.id.as_str()),
                })
                .collect();

            TailscaleStatusReport {
                sidecar_available: sidecar_path.is_some(),
                sidecar_path: sidecar_path.map(|p| p.to_string_lossy().into_owned()),
                backend_state: live.backend_state.clone(),
                auth_url: live
                    .auth_url
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string),
                last_error: st.last_error.clone().or_else(|| {
                    live.last_error
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string)
                }),
                settings,
                has_saved_auth_key,
                health: live.health.clone(),
                self_node: live.self_node.clone(),
                peers,
                last_sync_at: st.last_sync_at.clone(),
                syncing_peer_id,
            }
        } else {
            TailscaleStatusReport {
                sidecar_available: sidecar_path.is_some(),
                sidecar_path: sidecar_path.map(|p| p.to_string_lossy().into_owned()),
                backend_state: if st.sidecar.is_some() {
                    "Starting".to_string()
                } else {
                    "Stopped".to_string()
                },
                auth_url: None,
                last_error: st.last_error.clone(),
                settings,
                has_saved_auth_key,
                health: Vec::new(),
                self_node: None,
                peers: Vec::new(),
                last_sync_at: st.last_sync_at.clone(),
                syncing_peer_id,
            }
        }
    }

    pub async fn connect(
        self: &Arc<Self>,
        req: TailscaleConnectRequest,
    ) -> IpcResult<TailscaleStatusReport> {
        let _guard = self.lifecycle_lock.lock().await;

        let mut settings = load_tailscale_settings(&self.paths);
        if let Some(ref h) = req.hostname {
            settings.hostname = h.trim().to_string();
        }
        if let Some(ref cu) = req.control_url {
            let normalized = validate_optional_control_url(cu)?;
            settings.control_url = normalized;
        }
        if let Some(allow) = req.allow_peer_inbound {
            settings.allow_peer_inbound = allow;
        }
        if let Some(tunnel) = req.tunnel_private_remotes {
            settings.tunnel_private_remotes = tunnel;
        }
        settings.enabled = true;
        save_tailscale_settings(&self.paths, &settings)?;

        let effective_auth_key = match req.auth_key.as_deref().map(str::trim) {
            Some(k) if !k.is_empty() => {
                if req.save_auth_key.unwrap_or(true) {
                    let mut creds = load_credentials(&self.paths).unwrap_or_default();
                    creds.tailscale_auth_key = Some(k.to_string());
                    save_credentials(&self.paths, &creds)?;
                }
                k.to_string()
            }
            _ => load_credentials(&self.paths)
                .ok()
                .and_then(|c| c.tailscale_auth_key)
                .unwrap_or_default(),
        };

        let should_open_browser = req.open_browser.unwrap_or(true);
        let effective_hostname = self.resolve_hostname(&settings.hostname);

        // If sidecar isn't spawned yet, launch loopback PeerSyncServer + huma-tsnet sidecar.
        let need_spawn = self.state.read().await.sidecar.is_none();
        if need_spawn {
            self.spawn_sidecar_locked(&settings, &effective_hostname, &effective_auth_key)
                .await?;
        }

        let (control_addr, control_token, proxy_addr, proxy_secret) = {
            let st = self.state.read().await;
            let sc = st.sidecar.as_ref().ok_or_else(|| {
                IpcError::internal("huma-tsnet sidecar failed to stay running")
            })?;
            (
                sc.control_addr.clone(),
                sc.control_token.clone(),
                sc.proxy_addr.clone(),
                sc.proxy_secret.clone(),
            )
        };

        let up_payload = json!({
            "hostname": effective_hostname,
            "controlUrl": settings.control_url,
            "authKey": effective_auth_key,
            "allowPeerInbound": settings.allow_peer_inbound,
        });
        let live = self
            .post_sidecar_json(&control_addr, &control_token, "/v1/up", &up_payload)
            .await?;

        let mut auth_to_open: Option<String> = None;
        {
            let mut st = self.state.write().await;
            st.last_error = live
                .last_error
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            if live.backend_state == "Running" {
                st.opened_auth_url = None;
                st.last_error = None;
                set_active_tailnet_proxy(Some(TailnetProxyConfig {
                    proxy_addr: proxy_addr.clone(),
                    proxy_secret: proxy_secret.clone(),
                    tunnel_private_remotes: settings.tunnel_private_remotes,
                }));
            } else if should_open_browser {
                if let Some(ref url) = live.auth_url {
                    let trimmed = url.trim();
                    if !trimmed.is_empty() && st.opened_auth_url.as_deref() != Some(trimmed) {
                        st.opened_auth_url = Some(trimmed.to_string());
                        auth_to_open = Some(trimmed.to_string());
                    }
                }
            }
            st.last_status = Some(live);
        }

        if let Some(url) = auth_to_open {
            let _ = open_browser_url(&url);
        }

        self.ensure_watcher_started(should_open_browser).await;

        let report = self.build_status_report().await;
        self.emit_state(&report);
        append_sync_log(
            &self.paths.v2_sync_log_path,
            &format!(
                "[tailscale] connect initiated: state={} hostname={}",
                report.backend_state, effective_hostname
            ),
        );
        Ok(report)
    }

    async fn spawn_sidecar_locked(
        self: &Arc<Self>,
        settings: &TailscaleSettings,
        effective_hostname: &str,
        effective_auth_key: &str,
    ) -> IpcResult<()> {
        let bin_path = resolve_tsnet_binary_path(self.resource_dir.as_deref()).ok_or_else(|| {
            IpcError::new(
                "TSNET_BINARY_MISSING",
                "Built-in huma-tsnet binary not found. Run `bun run build:tsnet` in development or reinstall Huma Desktop.",
            )
        })?;

        let control_token = generate_random_hex(32);
        let proxy_secret = generate_random_hex(32);
        let peer_backend_token = generate_random_hex(32);

        // Start loopback-only PeerSyncServer before spawning huma-tsnet so inbound reverse proxy
        // has a live backend immediately when tsnet reaches Running.
        let engine_for_vault = Arc::clone(&self.engine);
        let paths_for_vault = self.paths.clone();
        let vault_provider = Arc::new(move || -> huma_storage::StorageResult<PeerVaultSnapshot> {
            let (db, cas, _clock) = engine_for_vault
                .open_store()
                .map_err(|e| StorageError::Other(e.message))?;
            let device_id = engine_for_vault.resolve_device_id();
            let device_name = read_json_object(&paths_for_vault.config_path)
                .ok()
                .and_then(|root| {
                    root.get("deviceName")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string)
                })
                .unwrap_or_else(|| device_id.clone());
            Ok(PeerVaultSnapshot {
                db,
                cas,
                device_id,
                device_name,
                huma_version: env!("CARGO_PKG_VERSION").to_string(),
            })
        });

        let weak_self = Arc::downgrade(self);
        let on_nudge = Arc::new(move |verified: VerifiedPeerContext, req: PeerNudgeRequest| {
            if let Some(svc) = weak_self.upgrade() {
                tauri::async_runtime::spawn(async move {
                    svc.handle_inbound_nudge(verified, req).await;
                });
            }
        });

        let peer_server = spawn_peer_sync_server(PeerSyncServerConfig {
            internal_token: peer_backend_token.clone(),
            vault_provider,
            on_nudge: Some(on_nudge),
        })
        .await
        .map_err(|e| IpcError::internal(format!("Failed to bind local Tailscale peer server: {e}")))?;

        let peer_backend_url = peer_server.base_url();

        let mut cmd = Command::new(&bin_path);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let _ = apply_proxy_env_to_tokio_command(&mut cmd, None, true);

        #[cfg(target_os = "windows")]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd.spawn().map_err(|e| {
            IpcError::io(
                format!("Failed to launch huma-tsnet ({})", bin_path.display()),
                e,
            )
        })?;

        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| IpcError::internal("huma-tsnet stdin unavailable"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| IpcError::internal("huma-tsnet stdout unavailable"))?;
        let stderr = child.stderr.take();

        if let Some(stderr_pipe) = stderr {
            let log_path = self.paths.v2_sync_log_path.clone();
            tokio::spawn(async move {
                let mut reader = BufReader::new(stderr_pipe).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    let trimmed = line.trim();
                    if !trimmed.is_empty() {
                        append_sync_log(&log_path, &format!("[huma-tsnet] {trimmed}"));
                    }
                }
            });
        }

        let init_cfg = SidecarInitConfig {
            state_dir: self.paths.v2_tailscale_dir.to_string_lossy().into_owned(),
            hostname: effective_hostname.to_string(),
            control_url: settings.control_url.clone(),
            auth_key: effective_auth_key.to_string(),
            control_token: control_token.clone(),
            proxy_secret: proxy_secret.clone(),
            peer_backend_url,
            peer_backend_token,
            mesh_port: settings.mesh_port,
            allow_peer_inbound: settings.allow_peer_inbound,
            auto_up: false,
        };
        let mut init_line = serde_json::to_string(&init_cfg)?;
        init_line.push('\n');
        stdin.write_all(init_line.as_bytes()).await.map_err(|e| {
            IpcError::io("Failed to send init config to huma-tsnet", e)
        })?;
        stdin.flush().await.map_err(|e| {
            IpcError::io("Failed to flush init config to huma-tsnet", e)
        })?;

        let mut stdout_reader = BufReader::new(stdout);
        let mut ready_line = String::new();
        let read_res = tokio::time::timeout(
            Duration::from_secs(12),
            stdout_reader.read_line(&mut ready_line),
        )
        .await;

        let ready_bytes = match read_res {
            Ok(Ok(n)) if n > 0 => ready_line,
            Ok(Ok(_)) => {
                let _ = child.kill().await;
                return Err(IpcError::internal(
                    "huma-tsnet exited immediately before reporting ready",
                ));
            }
            Ok(Err(e)) => {
                let _ = child.kill().await;
                return Err(IpcError::io("Failed reading huma-tsnet ready line", e));
            }
            Err(_) => {
                let _ = child.kill().await;
                return Err(IpcError::internal(
                    "Timed out waiting for huma-tsnet startup handshake",
                ));
            }
        };

        let ready: SidecarReadyMessage = serde_json::from_str(ready_bytes.trim()).map_err(|e| {
            IpcError::internal(format!(
                "Invalid huma-tsnet startup JSON ({e}): {}",
                ready_bytes.trim()
            ))
        })?;
        if !ready.ready {
            let _ = child.kill().await;
            return Err(IpcError::internal("huma-tsnet reported ready=false"));
        }

        // Drain any trailing stdout lines so child never blocks on stdout pipe buffer.
        tokio::spawn(async move {
            let mut lines = stdout_reader.lines();
            while let Ok(Some(_)) = lines.next_line().await {}
        });

        let mut st = self.state.write().await;
        st.sidecar = Some(RunningSidecar {
            child,
            _stdin_keepalive: stdin,
            control_addr: ready.control_addr,
            control_token,
            proxy_addr: ready.proxy_addr,
            proxy_secret,
            mesh_port: ready.mesh_port,
            peer_server,
            watcher_task: None,
        });
        st.initial_probe_done = false;
        st.last_error = None;
        Ok(())
    }

    async fn ensure_watcher_started(self: &Arc<Self>, auto_open_browser: bool) {
        let mut st = self.state.write().await;
        let Some(ref mut sc) = st.sidecar else {
            return;
        };
        if sc
            .watcher_task
            .as_ref()
            .is_some_and(|h| !h.is_finished())
        {
            return;
        }
        let svc = Arc::clone(self);
        sc.watcher_task = Some(tokio::spawn(async move {
            svc.watch_sidecar_loop(auto_open_browser).await;
        }));
    }

    async fn watch_sidecar_loop(self: Arc<Self>, auto_open_browser: bool) {
        let mut prev_state = String::new();
        let mut prev_auth_url: Option<String> = None;

        loop {
            let sidecar_meta = {
                let st = self.state.read().await;
                st.sidecar.as_ref().map(|sc| {
                    (
                        sc.control_addr.clone(),
                        sc.control_token.clone(),
                        sc.proxy_addr.clone(),
                        sc.proxy_secret.clone(),
                    )
                })
            };
            let Some((control_addr, control_token, proxy_addr, proxy_secret)) = sidecar_meta else {
                break;
            };

            let settings = load_tailscale_settings(&self.paths);
            let mut should_probe = false;
            let mut auth_to_open: Option<String> = None;
            let mut state_changed = false;

            match self.fetch_sidecar_status(&control_addr, &control_token).await {
                Ok(live) => {
                    let cur_state = live.backend_state.clone();
                    let cur_auth = live
                        .auth_url
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string);

                    if cur_state != prev_state || cur_auth != prev_auth_url {
                        state_changed = true;
                        prev_state = cur_state.clone();
                        prev_auth_url = cur_auth.clone();
                    }

                    {
                        let mut st = self.state.write().await;
                        if cur_state == "Running" {
                            st.opened_auth_url = None;
                            st.last_error = None;
                            set_active_tailnet_proxy(Some(TailnetProxyConfig {
                                proxy_addr: proxy_addr.clone(),
                                proxy_secret: proxy_secret.clone(),
                                tunnel_private_remotes: settings.tunnel_private_remotes,
                            }));
                            if !st.initial_probe_done {
                                st.initial_probe_done = true;
                                should_probe = true;
                            }
                        } else {
                            set_active_tailnet_proxy(None);
                            if auto_open_browser {
                                if let Some(ref url) = cur_auth {
                                    if st.opened_auth_url.as_deref() != Some(url.as_str()) {
                                        st.opened_auth_url = Some(url.clone());
                                        auth_to_open = Some(url.clone());
                                    }
                                }
                            }
                        }
                        st.last_status = Some(live);
                    }
                }
                Err(_) => {
                    // Check if sidecar died unexpectedly; exit watcher cleanly.
                    if self.state.read().await.sidecar.is_none() {
                        break;
                    }
                }
            }

            if let Some(url) = auth_to_open {
                let _ = open_browser_url(&url);
            }

            if should_probe {
                if let Ok(probed) = self
                    .post_sidecar_json(&control_addr, &control_token, "/v1/probe-peers", &json!({}))
                    .await
                {
                    let mut st = self.state.write().await;
                    st.last_status = Some(probed);
                    state_changed = true;
                }
            }

            if state_changed {
                let report = self.build_status_report().await;
                self.emit_state(&report);
            }

            let sleep_dur = if prev_state == "Running" {
                Duration::from_secs(20)
            } else {
                Duration::from_millis(1200)
            };
            tokio::time::sleep(sleep_dur).await;
        }
    }

    pub async fn disconnect(&self) -> IpcResult<TailscaleStatusReport> {
        let _guard = self.lifecycle_lock.lock().await;
        set_active_tailnet_proxy(None);

        let mut settings = load_tailscale_settings(&self.paths);
        settings.enabled = false;
        save_tailscale_settings(&self.paths, &settings)?;

        let control_info = {
            let st = self.state.read().await;
            st.sidecar
                .as_ref()
                .map(|s| (s.control_addr.clone(), s.control_token.clone()))
        };
        if let Some((addr, token)) = control_info {
            let _ = self
                .post_sidecar_json(&addr, &token, "/v1/down", &json!({}))
                .await;
        }

        self.teardown_sidecar_locked().await;
        let report = self.build_status_report().await;
        self.emit_state(&report);
        append_sync_log(&self.paths.v2_sync_log_path, "[tailscale] disconnected");
        Ok(report)
    }

    pub async fn logout(&self) -> IpcResult<TailscaleStatusReport> {
        let _guard = self.lifecycle_lock.lock().await;
        set_active_tailnet_proxy(None);

        let control_info = {
            let st = self.state.read().await;
            st.sidecar
                .as_ref()
                .map(|s| (s.control_addr.clone(), s.control_token.clone()))
        };
        if let Some((addr, token)) = control_info {
            let _ = self
                .post_sidecar_json(&addr, &token, "/v1/logout", &json!({}))
                .await;
        }

        self.teardown_sidecar_locked().await;

        if self.paths.v2_tailscale_dir.is_dir() {
            let _ = fs::remove_dir_all(&self.paths.v2_tailscale_dir);
        }

        if let Ok(mut creds) = load_credentials(&self.paths) {
            if creds.tailscale_auth_key.take().is_some() {
                let _ = save_credentials(&self.paths, &creds);
            }
        }

        let mut settings = load_tailscale_settings(&self.paths);
        settings.enabled = false;
        save_tailscale_settings(&self.paths, &settings)?;

        {
            let mut st = self.state.write().await;
            st.peer_last_synced.clear();
            st.last_error = None;
            st.opened_auth_url = None;
        }

        let report = self.build_status_report().await;
        self.emit_state(&report);
        append_sync_log(
            &self.paths.v2_sync_log_path,
            "[tailscale] logged out and cleared local node state",
        );
        Ok(report)
    }

    async fn teardown_sidecar_locked(&self) {
        let taken = {
            let mut st = self.state.write().await;
            st.last_status = None;
            st.opened_auth_url = None;
            st.initial_probe_done = false;
            st.sidecar.take()
        };
        if let Some(mut sc) = taken {
            if let Some(handle) = sc.watcher_task.take() {
                handle.abort();
            }
            drop(sc._stdin_keepalive);
            let _ = tokio::time::timeout(Duration::from_secs(2), sc.child.wait()).await;
            let _ = sc.child.kill().await;
            sc.peer_server.shutdown();
        }
    }

    pub async fn shutdown(&self) {
        set_active_tailnet_proxy(None);
        let _guard = self.lifecycle_lock.lock().await;
        self.teardown_sidecar_locked().await;
    }

    pub async fn update_settings(
        &self,
        patch: TailscaleSettingsPatch,
    ) -> IpcResult<TailscaleStatusReport> {
        let mut settings = load_tailscale_settings(&self.paths);
        if let Some(v) = patch.auto_connect {
            settings.auto_connect = v;
        }
        if let Some(v) = patch.auto_sync {
            settings.auto_sync = v;
        }
        if let Some(v) = patch.allow_peer_inbound {
            settings.allow_peer_inbound = v;
        }
        if let Some(v) = patch.tunnel_private_remotes {
            settings.tunnel_private_remotes = v;
        }
        if let Some(ref h) = patch.hostname {
            settings.hostname = h.trim().to_string();
        }
        if let Some(ref cu) = patch.control_url {
            settings.control_url = validate_optional_control_url(cu)?;
        }
        save_tailscale_settings(&self.paths, &settings)?;

        if patch.clear_auth_key.unwrap_or(false) {
            if let Ok(mut creds) = load_credentials(&self.paths) {
                creds.tailscale_auth_key = None;
                let _ = save_credentials(&self.paths, &creds);
            }
        } else if let Some(ref key) = patch.auth_key {
            let trimmed = key.trim();
            if !trimmed.is_empty() {
                let mut creds = load_credentials(&self.paths).unwrap_or_default();
                creds.tailscale_auth_key = Some(trimmed.to_string());
                save_credentials(&self.paths, &creds)?;
            }
        }

        // Propagate live runtime toggles to running sidecar and Tailnet proxy registry.
        let live_meta = {
            let st = self.state.read().await;
            let running = st
                .last_status
                .as_ref()
                .is_some_and(|s| s.backend_state == "Running");
            st.sidecar.as_ref().map(|sc| {
                (
                    sc.control_addr.clone(),
                    sc.control_token.clone(),
                    sc.proxy_addr.clone(),
                    sc.proxy_secret.clone(),
                    running,
                )
            })
        };

        if let Some((control_addr, control_token, proxy_addr, proxy_secret, running)) = live_meta {
            if running {
                set_active_tailnet_proxy(Some(TailnetProxyConfig {
                    proxy_addr,
                    proxy_secret,
                    tunnel_private_remotes: settings.tunnel_private_remotes,
                }));
            }
            if let Some(allow) = patch.allow_peer_inbound {
                if let Ok(live) = self
                    .post_sidecar_json(
                        &control_addr,
                        &control_token,
                        "/v1/config",
                        &json!({ "allowPeerInbound": allow }),
                    )
                    .await
                {
                    let mut st = self.state.write().await;
                    st.last_status = Some(live);
                }
            }
        }

        let report = self.build_status_report().await;
        self.emit_state(&report);
        Ok(report)
    }

    pub async fn refresh_peers(&self) -> IpcResult<TailscaleStatusReport> {
        let control_info = {
            let st = self.state.read().await;
            st.sidecar
                .as_ref()
                .map(|s| (s.control_addr.clone(), s.control_token.clone()))
        };
        let Some((addr, token)) = control_info else {
            return Ok(self.build_status_report().await);
        };

        let live = self
            .post_sidecar_json(&addr, &token, "/v1/probe-peers", &json!({}))
            .await?;
        {
            let mut st = self.state.write().await;
            st.last_status = Some(live);
        }
        let report = self.build_status_report().await;
        self.emit_state(&report);
        Ok(report)
    }

    pub async fn auto_connect_on_boot(self: &Arc<Self>) {
        let settings = load_tailscale_settings(&self.paths);
        if !settings.enabled || !settings.auto_connect {
            return;
        }
        if resolve_tsnet_binary_path(self.resource_dir.as_deref()).is_none() {
            return;
        }
        let req = TailscaleConnectRequest {
            open_browser: Some(false),
            ..Default::default()
        };
        if let Err(err) = self.connect(req).await {
            append_sync_log(
                &self.paths.v2_sync_log_path,
                &format!("[tailscale] boot auto-connect skipped/failed: {}", err.message),
            );
        }
    }

    async fn handle_inbound_nudge(
        self: &Arc<Self>,
        verified: VerifiedPeerContext,
        _req: PeerNudgeRequest,
    ) {
        let settings = load_tailscale_settings(&self.paths);
        if !settings.auto_sync || !settings.allow_peer_inbound {
            return;
        }
        if !self.paths.is_initialized() {
            return;
        }
        let target_id = if !verified.node_id.trim().is_empty() {
            Some(verified.node_id.clone())
        } else {
            None
        };
        // Avoid infinite nudge loops by setting `send_nudge: false` on reactive pull.
        let _ = self.sync_peers(target_id.as_deref(), false).await;
    }

    pub async fn is_auto_sync_ready(&self) -> bool {
        let settings = load_tailscale_settings(&self.paths);
        if !settings.enabled || !settings.auto_sync {
            return false;
        }
        let st = self.state.read().await;
        st.sidecar.is_some()
            && st
                .last_status
                .as_ref()
                .is_some_and(|s| s.backend_state == "Running")
    }

    /// Syncs with a specific Huma peer (`peer_id = Some(...)`) or all online same-account Huma
    /// peers in the Tailnet (`peer_id = None`).
    pub async fn sync_peers(
        self: &Arc<Self>,
        peer_id: Option<&str>,
        send_nudge: bool,
    ) -> IpcResult<TailscaleSyncPeersResult> {
        let _sync_guard = self.sync_lock.lock().await;

        let (proxy_addr, proxy_secret, mesh_port, control_addr, control_token) = {
            let st = self.state.read().await;
            let sc = st.sidecar.as_ref().ok_or_else(|| {
                IpcError::new(
                    "TAILSCALE_NOT_CONNECTED",
                    "Tailscale is not connected. Join your tailnet first.",
                )
            })?;
            let running = st
                .last_status
                .as_ref()
                .is_some_and(|s| s.backend_state == "Running");
            if !running {
                return Err(IpcError::new(
                    "TAILSCALE_NOT_READY",
                    "Tailscale node is not yet online. Complete login authorization first.",
                ));
            }
            (
                sc.proxy_addr.clone(),
                sc.proxy_secret.clone(),
                sc.mesh_port,
                sc.control_addr.clone(),
                sc.control_token.clone(),
            )
        };

        // Refresh live peer probes so we have fresh online status & IPs.
        if let Ok(probed) = self
            .post_sidecar_json(&control_addr, &control_token, "/v1/probe-peers", &json!({}))
            .await
        {
            let mut st = self.state.write().await;
            st.last_status = Some(probed);
        }

        let target_peers: Vec<TailscalePeerNode> = {
            let report = self.build_status_report().await;
            report
                .peers
                .into_iter()
                .filter(|p| {
                    if let Some(wanted) = peer_id {
                        p.id == wanted || p.hostname == wanted
                    } else {
                        p.same_user && p.online && p.is_huma_peer
                    }
                })
                .collect()
        };

        if target_peers.is_empty() {
            if let Some(wanted) = peer_id {
                return Err(IpcError::not_found(format!(
                    "Tailscale Huma peer '{wanted}' is offline or unavailable"
                )));
            }
            return Ok(TailscaleSyncPeersResult {
                synced_peers: 0,
                total_pulled_events: 0,
                total_pulled_sessions: 0,
                total_pulled_turns: 0,
                total_downloaded_bytes: 0,
                reports: Vec::new(),
                errors: Vec::new(),
            });
        }

        let (db, cas, clock) = self.engine.open_store()?;
        let local_device_id = self.engine.resolve_device_id();
        let local_device_name = self.resolve_device_name();

        let mut reports: Vec<PeerSyncReport> = Vec::new();
        let mut errors: Vec<String> = Vec::new();
        let mut total_pulled_events = 0usize;
        let mut total_pulled_sessions = 0usize;
        let mut total_pulled_turns = 0usize;
        let mut total_downloaded_bytes = 0u64;

        for peer in target_peers {
            let Some(peer_ip) = select_peer_ip(&peer.tailscale_ips) else {
                errors.push(format!("{}: no Tailscale IP available", peer.hostname));
                continue;
            };
            let display_name = peer
                .huma_device_name
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| peer.hostname.clone());

            {
                let mut st = self.state.write().await;
                st.syncing_peer_id = Some(peer.id.clone());
            }
            self.emit_state(&self.build_status_report().await);

            let base_url = format_host_port_http(&peer_ip, mesh_port);
            let client = TailscalePeerClient::new(TailscalePeerEndpoint {
                peer_id: peer.id.clone(),
                peer_name: display_name.clone(),
                base_url,
                tailnet_proxy: Some((proxy_addr.clone(), proxy_secret.clone())),
                direct_internal_token: None,
            })
            .map_err(|e| IpcError::internal(e.to_string()))?;

            let svc_progress = Arc::clone(self);
            let opts = PeerSyncOptions {
                local_device_id: local_device_id.clone(),
                local_device_name: local_device_name.clone(),
                local_mesh_port: mesh_port,
                hydration_mode: HydrationMode::OnDemand,
                send_nudge,
                on_progress: Some(Arc::new(move |prog| {
                    svc_progress.emit_progress(prog);
                })),
            };

            match client.sync_with_peer(&db, &cas, &clock, &opts).await {
                Ok(rep) => {
                    let synced_at = now_iso_string();
                    total_pulled_events += rep.pulled_events;
                    total_pulled_sessions += rep.pulled_sessions;
                    total_pulled_turns += rep.pulled_turns;
                    total_downloaded_bytes += rep.downloaded_bytes;

                    {
                        let mut st = self.state.write().await;
                        st.peer_last_synced.insert(peer.id.clone(), synced_at.clone());
                        st.last_sync_at = Some(synced_at.clone());
                        st.syncing_peer_id = None;
                    }

                    append_sync_log(
                        &self.paths.v2_sync_log_path,
                        &format!(
                            "[tailscale] synced peer={} ({}) events={} sessions={} turns={} bytes={}",
                            display_name,
                            peer_ip,
                            rep.pulled_events,
                            rep.pulled_sessions,
                            rep.pulled_turns,
                            rep.downloaded_bytes
                        ),
                    );

                    if rep.pulled_sessions > 0 || rep.pulled_turns > 0 {
                        self.emit_pulled(SyncPulledEvent {
                            remote_name: format!("tailscale:{}", display_name),
                            pulled_sessions: rep.pulled_sessions,
                            pulled_turns: rep.pulled_turns,
                            completed_waves: 1,
                            total_waves: 1,
                        });
                    }
                    reports.push(rep);
                }
                Err(err) => {
                    {
                        let mut st = self.state.write().await;
                        st.syncing_peer_id = None;
                    }
                    let msg = format!("{display_name}: {err}");
                    append_sync_log(
                        &self.paths.v2_sync_log_path,
                        &format!("[tailscale] peer sync failed: {msg}"),
                    );
                    errors.push(msg);
                }
            }

            self.emit_state(&self.build_status_report().await);
        }

        Ok(TailscaleSyncPeersResult {
            synced_peers: reports.len(),
            total_pulled_events,
            total_pulled_sessions,
            total_pulled_turns,
            total_downloaded_bytes,
            reports,
            errors,
        })
    }

    /// Fallback lazy chunk hydration from online Tailscale Huma peers when a session head's
    /// native mirror chunks were pulled over Tailscale (or no cloud remote is configured).
    pub async fn hydrate_head_chunks(
        &self,
        session_id: &str,
        head_id: &str,
    ) -> IpcResult<HydrateHeadResult> {
        let (proxy_addr, proxy_secret, mesh_port) = {
            let st = self.state.read().await;
            let sc = st.sidecar.as_ref().ok_or_else(|| {
                IpcError::new(
                    "TAILSCALE_NOT_CONNECTED",
                    "Tailscale is not connected for peer chunk hydration",
                )
            })?;
            (sc.proxy_addr.clone(), sc.proxy_secret.clone(), sc.mesh_port)
        };

        let (db, cas, _clock) = self.engine.open_store()?;
        let sid = SessionId::from_str(session_id.trim())
            .map_err(|e| IpcError::invalid_input(format!("Invalid sessionId: {e}")))?;
        let hid = HeadId::parse(head_id.trim())
            .map_err(|e| IpcError::invalid_input(format!("Invalid headId: {e}")))?;

        let head = db
            .get_head(sid, &hid)
            .map_err(|e| IpcError::internal(e.to_string()))?
            .ok_or_else(|| IpcError::not_found(format!("Head not found: {sid}/{hid}")))?;

        let mut missing: Vec<ContentHash> = Vec::new();
        let mut seen: HashSet<ContentHash> = HashSet::new();
        if let Some(ref snap_hash) = head.head_snapshot_hash {
            if let Ok(Some(snap)) = db.get_snapshot(snap_hash) {
                for art in &snap.artifacts {
                    for ch in &art.chunk_hashes {
                        if seen.insert(ch.clone()) && !cas.has_chunk(ch.as_str()) {
                            missing.push(ch.clone());
                        }
                    }
                }
            }
        }

        if missing.is_empty() {
            return Ok(HydrateHeadResult {
                session_id: sid.to_string(),
                head_id: hid.as_str().to_string(),
                chunks_downloaded: 0,
                bytes_downloaded: 0,
                hydrated: true,
            });
        }

        let online_peers: Vec<TailscalePeerNode> = self
            .build_status_report()
            .await
            .peers
            .into_iter()
            .filter(|p| p.same_user && p.online && p.is_huma_peer)
            .collect();

        let mut total_chunks = 0usize;
        let mut total_bytes = 0u64;

        for peer in online_peers {
            let remaining: Vec<ContentHash> = missing
                .iter()
                .filter(|ch| !cas.has_chunk(ch.as_str()))
                .cloned()
                .collect();
            if remaining.is_empty() {
                break;
            }
            let Some(peer_ip) = select_peer_ip(&peer.tailscale_ips) else {
                continue;
            };
            let client = match TailscalePeerClient::new(TailscalePeerEndpoint {
                peer_id: peer.id.clone(),
                peer_name: peer.hostname.clone(),
                base_url: format_host_port_http(&peer_ip, mesh_port),
                tailnet_proxy: Some((proxy_addr.clone(), proxy_secret.clone())),
                direct_internal_token: None,
            }) {
                Ok(c) => c,
                Err(_) => continue,
            };
            if let Ok((dl_chunks, dl_bytes)) = client.hydrate_chunks(&db, &cas, &remaining).await {
                total_chunks += dl_chunks;
                total_bytes += dl_bytes;
            }
        }

        let hydrated = missing.iter().all(|ch| cas.has_chunk(ch.as_str()));
        if hydrated && head.has_native_mirror && !head.native_mirror_hydrated {
            let mut updated = head.clone();
            updated.native_mirror_hydrated = true;
            let _ = db.upsert_head(&updated);
        }

        Ok(HydrateHeadResult {
            session_id: sid.to_string(),
            head_id: hid.as_str().to_string(),
            chunks_downloaded: total_chunks,
            bytes_downloaded: total_bytes,
            hydrated,
        })
    }

    async fn fetch_sidecar_status(
        &self,
        control_addr: &str,
        control_token: &str,
    ) -> IpcResult<SidecarStatusResponse> {
        let resp = self
            .http
            .get(format!("http://{control_addr}/v1/status"))
            .header("Authorization", format!("Bearer {control_token}"))
            .send()
            .await
            .map_err(|e| IpcError::internal(format!("huma-tsnet status request failed: {e}")))?;
        if !resp.status().is_success() {
            let code = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(IpcError::internal(format!(
                "huma-tsnet status HTTP {code}: {}",
                body.trim()
            )));
        }
        resp.json::<SidecarStatusResponse>()
            .await
            .map_err(|e| IpcError::internal(format!("decode huma-tsnet status failed: {e}")))
    }

    async fn post_sidecar_json(
        &self,
        control_addr: &str,
        control_token: &str,
        path: &str,
        payload: &Value,
    ) -> IpcResult<SidecarStatusResponse> {
        let resp = self
            .http
            .post(format!("http://{control_addr}{path}"))
            .header("Authorization", format!("Bearer {control_token}"))
            .json(payload)
            .send()
            .await
            .map_err(|e| IpcError::internal(format!("huma-tsnet {path} request failed: {e}")))?;
        if !resp.status().is_success() {
            let code = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(IpcError::internal(format!(
                "huma-tsnet {path} HTTP {code}: {}",
                body.trim()
            )));
        }
        resp.json::<SidecarStatusResponse>()
            .await
            .map_err(|e| IpcError::internal(format!("decode huma-tsnet {path} response failed: {e}")))
    }
}

pub fn load_tailscale_settings(paths: &HumaPaths) -> TailscaleSettings {
    let Ok(root) = read_json_object(&paths.config_path) else {
        return TailscaleSettings::default();
    };
    let Some(ts_val) = root.get("tailscale") else {
        return TailscaleSettings::default();
    };
    serde_json::from_value::<TailscaleSettings>(ts_val.clone()).unwrap_or_default()
}

pub fn save_tailscale_settings(paths: &HumaPaths, settings: &TailscaleSettings) -> IpcResult<()> {
    let mut root = read_json_object(&paths.config_path).unwrap_or_default();
    root.insert("tailscale".to_string(), serde_json::to_value(settings)?);
    root.insert("updatedAt".to_string(), Value::String(now_iso_string()));
    write_json_atomic(&paths.config_path, &Value::Object(root), 0o600)
}

pub fn validate_optional_control_url(raw: &str) -> IpcResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    let parsed = Url::parse(trimmed).map_err(|e| {
        IpcError::invalid_input(format!(
            "Invalid Tailscale/Headscale control URL '{trimmed}': {e}"
        ))
    })?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    if scheme != "https" && scheme != "http" {
        return Err(IpcError::invalid_input(
            "Control URL must start with https:// or http://",
        ));
    }
    if parsed.host_str().is_none() {
        return Err(IpcError::invalid_input("Control URL must include a host"));
    }
    Ok(trimmed.trim_end_matches('/').to_string())
}

pub fn sanitize_tailscale_hostname(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    let mut out = String::new();
    let mut last_dash = false;
    for ch in lower.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
        if out.len() >= 48 {
            break;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        return "huma-device".to_string();
    }
    if trimmed == "huma" || trimmed.starts_with("huma-") {
        trimmed
    } else {
        let suffix: String = trimmed.chars().take(43).collect();
        format!("huma-{}", suffix.trim_end_matches('-'))
    }
}

fn host_target_triple() -> &'static str {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        "aarch64-apple-darwin"
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        "x86_64-apple-darwin"
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        "x86_64-pc-windows-msvc"
    }
    #[cfg(all(target_os = "windows", target_arch = "aarch64"))]
    {
        "aarch64-pc-windows-msvc"
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        "x86_64-unknown-linux-gnu"
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        "aarch64-unknown-linux-gnu"
    }
}

/// Locates the bundled `huma-tsnet` sidecar across packaged `.app`/NSIS/AppImage bundles and
/// local dev builds.
pub fn resolve_tsnet_binary_path(resource_dir: Option<&Path>) -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("HUMA_TSNET_BIN") {
        let p = PathBuf::from(explicit.trim());
        if is_executable_file(&p) {
            return Some(p);
        }
    }

    let ext = if cfg!(target_os = "windows") {
        ".exe"
    } else {
        ""
    };
    let plain_name = format!("huma-tsnet{ext}");
    let triple_name = format!("huma-tsnet-{}{ext}", host_target_triple());

    // 1. Packaged Tauri externalBin sibling next to current executable (`Huma.app/Contents/MacOS/huma-tsnet`)
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for name in [&plain_name, &triple_name] {
                let candidate = dir.join(name);
                if is_executable_file(&candidate) {
                    return Some(candidate);
                }
            }
        }
    }

    // 2. Resource directory fallback
    if let Some(res) = resource_dir {
        for candidate in [
            res.join(&plain_name),
            res.join("binaries").join(&triple_name),
            res.join("binaries").join(&plain_name),
        ] {
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }

    // 3. Local dev workspace fallback (`apps/desktop/src-tauri/binaries/huma-tsnet-<triple>`)
    let manifest_bin = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("binaries")
        .join(&triple_name);
    if is_executable_file(&manifest_bin) {
        return Some(manifest_bin);
    }

    // 4. PATH fallback
    find_binary_in_path("huma-tsnet", None)
}

fn select_peer_ip(ips: &[String]) -> Option<String> {
    // Prefer IPv4 Tailscale CGNAT address (`100.x.y.z`), fall back to IPv6.
    if let Some(v4) = ips.iter().find(|ip| ip.contains('.')) {
        return Some(v4.clone());
    }
    ips.first().cloned()
}

fn format_host_port_http(ip: &str, port: u16) -> String {
    if ip.contains(':') && !ip.starts_with('[') {
        format!("http://[{ip}]:{port}")
    } else {
        format!("http://{ip}:{port}")
    }
}

fn generate_random_hex(byte_len: usize) -> String {
    let mut buf = vec![0u8; byte_len];
    rand::thread_rng().fill_bytes(&mut buf);
    hex::encode(buf)
}

#[allow(dead_code)]
pub fn default_mesh_port() -> u16 {
    DEFAULT_TAILSCALE_MESH_PORT
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_hostname_normalizes_and_prefixes_huma() {
        assert_eq!(
            sanitize_tailscale_hostname("Work MacBook Pro"),
            "huma-work-macbook-pro"
        );
        assert_eq!(
            sanitize_tailscale_hostname("huma-macstudio"),
            "huma-macstudio"
        );
        assert_eq!(sanitize_tailscale_hostname("   "), "huma-device");
    }

    #[test]
    fn control_url_validation_accepts_empty_and_headscale_urls() {
        assert_eq!(validate_optional_control_url("").unwrap(), "");
        assert_eq!(
            validate_optional_control_url("https://hs.example.com/").unwrap(),
            "https://hs.example.com"
        );
        assert!(validate_optional_control_url("ftp://bad.example.com").is_err());
        assert!(validate_optional_control_url("not-a-url").is_err());
    }
}
