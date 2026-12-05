//! In-Process Tokio Tray Sync Service (replaces legacy detached PID/SIGUSR1 `daemon.rs`, ADR-3).
//!
//! Runs inside the single Huma Desktop process with:
//! - TCC-guarded `notify` filesystem watcher on detected enabled harness directories
//! - Debounce + periodic poll interval + macOS HID idle detection (`ioreg -c IOHIDSystem`)
//! - `eco` / `balanced` / `fast` resource-profile pacing
//! - Structured log writer (`~/.huma/v2/sync.log`)
//! - Push notifications on every state transition (`daemon:state-changed`)
//! - Graceful shutdown & legacy external v1 daemon PID cleanup

use crate::config::{
    load_desktop_prefs, now_iso_string, read_json_object, read_resource_profile,
    save_desktop_prefs,
};
use crate::engine::{
    IngestBatchSummary, IngestSessionsParams, V2Engine, DEFAULT_AUTO_MIRROR_PER_CYCLE,
};
use crate::error::{strip_ansi_escapes, IpcError, IpcResult};
use crate::paths::{user_home_dir, HumaPaths};
use crate::permissions::is_protected_or_symlink_to_protected;
use crate::remotes::{
    is_remote_sync_in_flight, remote_sync_lock_key, ModeBSseFingerprint, RemoteSyncGuard,
};
use crate::types::{
    AutoMirrorRunReport, DaemonControlResponse, DaemonLogsResponse, DaemonStateFile,
    DaemonStatusReport, DaemonStopResponse, DaemonSyncNowResponse, PullProgressReport,
    SyncPulledEvent, UploadProgressReport,
};
use futures_util::FutureExt;
use huma_core::model::SnapshotKind;
use huma_storage::mode_a::{
    BidirectionalSyncReport, PullProgress, PullProgressCallback, PullReport, PushProgress,
    PushProgressCallback,
};
use huma_storage::mode_b::{ModeBServerCatalog, ModeBSseEvent};
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use serde_json::{json, Value};
use std::any::Any;
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot, watch, RwLock};
use uuid::Uuid;

const MAX_SYNC_LOG_BYTES: u64 = 2 * 1024 * 1024; // 2 MiB rolling cap
const SSE_PULL_DEBOUNCE: Duration = Duration::from_millis(200);
const SSE_RECONNECT_INITIAL_BACKOFF: Duration = Duration::from_millis(500);
const SSE_RECONNECT_MAX_BACKOFF: Duration = Duration::from_secs(60);
const UPLOAD_PROGRESS_THROTTLE: Duration = Duration::from_millis(300);
const PULL_PROGRESS_THROTTLE: Duration = Duration::from_millis(150);
const STARTUP_CATCHUP_DELAY: Duration = Duration::from_secs(5);
const AUTO_MAINT_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
const AUTO_MAINT_MIN_WAL_SEGMENTS: usize = 16;
const AUTO_MAINT_GC_GRACE_DAYS: u32 = 7;

/// Extracts a readable diagnostic message from a caught panic payload.
pub(crate) fn format_panic_payload(payload: &(dyn Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic payload".to_string()
    }
}

fn resting_phase(st: &InnerState, has_error: bool) -> String {
    if has_error {
        "error".to_string()
    } else if st.paused {
        "paused".to_string()
    } else if st.running {
        "watching".to_string()
    } else {
        "idle".to_string()
    }
}

struct AbortHandleOnDrop(Option<tokio::task::AbortHandle>);

impl Drop for AbortHandleOnDrop {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }
}

/// RAII guard guaranteeing `SyncService` never stays wedged in `"snapshotting"` / `"pulling"` /
/// `"uploading"` with stale `active_remote` / `pull_progress` / `upload_progress` on early return,
/// cancellation, or panic.
pub struct SyncPhaseResetGuard {
    svc: Arc<SyncService>,
    remote_name: Option<String>,
    armed: bool,
}

impl SyncPhaseResetGuard {
    /// Disarms the guard after the caller has cleanly updated final sync state.
    pub fn disarm(&mut self) {
        self.armed = false;
    }

    fn apply_reset(
        st: &mut InnerState,
        remote_name: &Option<String>,
        panicking: bool,
        paths: &HumaPaths,
    ) -> DaemonStatusReport {
        if panicking && st.last_error.is_none() {
            st.last_error = Some("Sync operation aborted unexpectedly".to_string());
        }
        if remote_name.is_none() || st.active_remote == *remote_name {
            st.active_remote = None;
            st.upload_progress = None;
            st.pull_progress = None;
            st.in_flight_pull = InFlightPullMetrics::default();
        } else if let Some(rname) = remote_name.as_deref() {
            if st
                .upload_progress
                .as_ref()
                .is_some_and(|p| p.remote_name == rname)
            {
                st.upload_progress = None;
            }
            if st
                .pull_progress
                .as_ref()
                .is_some_and(|p| p.remote_name == rname)
            {
                st.pull_progress = None;
                st.in_flight_pull = InFlightPullMetrics::default();
            }
        }
        if st.active_remote.is_none()
            && (st.phase == "snapshotting"
                || st.phase == "pulling"
                || st.phase == "uploading"
                || panicking)
        {
            st.phase = if st.last_error.is_some() || panicking {
                "error".to_string()
            } else if st.paused {
                "paused".to_string()
            } else {
                "idle".to_string()
            };
        }
        st.to_status_report(paths)
    }
}

impl Drop for SyncPhaseResetGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        self.armed = false;
        self.svc.progress_gen.fetch_add(1, AtomicOrdering::SeqCst);
        let panicking = std::thread::panicking();

        if let Ok(mut st) = self.svc.state.try_write() {
            let report =
                Self::apply_reset(&mut st, &self.remote_name, panicking, &self.svc.paths);
            drop(st);
            self.svc.notify_state_changed(report);
        } else if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let svc = Arc::clone(&self.svc);
            let remote_name = self.remote_name.clone();
            handle.spawn(async move {
                let mut st = svc.state.write().await;
                let report = Self::apply_reset(&mut st, &remote_name, panicking, &svc.paths);
                drop(st);
                svc.notify_state_changed(report);
            });
        }
    }
}

/// Formats an [`IpcError`] into a clean, ANSI-free, non-duplicated single-line message suitable
/// for `DaemonState.lastError` and `sync.log`.
pub fn format_ipc_error_readable(err: &IpcError) -> String {
    let msg = strip_ansi_escapes(&err.message).trim().to_string();
    match err
        .detail
        .as_deref()
        .map(|d| strip_ansi_escapes(d).trim().to_string())
    {
        Some(detail) if !detail.is_empty() && !msg.contains(&detail) => {
            if msg.is_empty() {
                detail
            } else {
                format!("{msg} ({detail})")
            }
        }
        _ => msg,
    }
}

#[derive(Debug, Default)]
struct ProgressThrottleState {
    last_emit: Option<Instant>,
    last_stage: String,
    last_wave_index: usize,
    last_completed_objects: usize,
    last_completed_events: usize,
}

#[derive(Debug, Default)]
struct PullProgressThrottleState {
    last_emit: Option<Instant>,
    last_stage: String,
    last_completed_waves: usize,
    last_completed_objects: usize,
    last_pulled_sessions: usize,
    last_pulled_turns: usize,
    last_emitted_pulled_sessions: usize,
    last_logged_wave: usize,
}

#[derive(Debug, Clone, Default)]
struct InFlightPullMetrics {
    pulled_sessions: usize,
    pulled_turns: usize,
    completed_waves: usize,
    total_waves: usize,
    emitted_pulled_sessions: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PullCompletionStats {
    pub pulled_sessions: usize,
    pub pulled_turns: usize,
}

pub type StateChangeCallback = Arc<dyn Fn(DaemonStatusReport) + Send + Sync>;
pub type SyncPulledCallback = Arc<dyn Fn(SyncPulledEvent) + Send + Sync>;
pub type AutoMirrorCallback = Arc<dyn Fn(AutoMirrorRunReport) + Send + Sync>;

#[derive(Debug, Clone)]
pub struct SyncServiceOptions {
    pub interval_seconds: u64,
    pub idle_seconds: u64,
    pub remote_name: Option<String>,
    pub auto_push: bool,
    pub resource_profile: String,
}

impl SyncServiceOptions {
    pub fn from_config(paths: &HumaPaths) -> Self {
        let root = paths
            .config_path
            .is_file()
            .then(|| read_json_object(&paths.config_path).ok())
            .flatten()
            .unwrap_or_default();

        let resource_profile = read_resource_profile(paths).to_string();
        let default_interval = match resource_profile.as_str() {
            "eco" => 600,
            "fast" => 60,
            _ => 300,
        };
        let default_idle = match resource_profile.as_str() {
            "eco" => 240,
            "fast" => 30,
            _ => 180,
        };

        let interval_seconds = root
            .get("intervalSeconds")
            .and_then(Value::as_u64)
            .filter(|&v| v > 0)
            .unwrap_or(default_interval);
        let idle_seconds = root
            .get("idleSeconds")
            .and_then(Value::as_u64)
            .unwrap_or(default_idle);
        let remote_name = root
            .get("defaultRemote")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let auto_push = root
            .get("autoSync")
            .and_then(Value::as_bool)
            .unwrap_or(true);

        Self {
            interval_seconds,
            idle_seconds,
            remote_name,
            auto_push,
            resource_profile,
        }
    }

    pub fn effective_interval(&self) -> Duration {
        let secs = match self.resource_profile.as_str() {
            "eco" => self.interval_seconds.max(120),
            "fast" => self.interval_seconds.clamp(15, 300),
            _ => self.interval_seconds.max(30),
        };
        Duration::from_secs(secs)
    }
}

#[derive(Debug, Clone)]
struct InnerState {
    running: bool,
    paused: bool,
    phase: String,
    started_at: Option<String>,
    stopped_at: Option<String>,
    options: SyncServiceOptions,
    total_ticks: u64,
    total_commits: u64,
    total_syncs: u64,
    last_tick_at: Option<String>,
    last_sync: Option<Value>,
    last_error: Option<String>,
    pending_upload: bool,
    pending_upload_commits: u64,
    pending_upload_sessions: u64,
    last_activity_at: Option<String>,
    last_upload_at: Option<String>,
    tracked_sessions_count: u64,
    last_sync_now_nonce: Option<String>,
    sse_active: bool,
    upload_progress: Option<UploadProgressReport>,
    pull_progress: Option<PullProgressReport>,
    last_pull_at: Option<String>,
    last_pull_sessions: Option<usize>,
    last_pull_turns: Option<usize>,
    remote_sessions_count: Option<usize>,
    remote_devices_count: Option<usize>,
    active_remote: Option<String>,
    in_flight_pull: InFlightPullMetrics,
}

impl InnerState {
    fn new(paths: &HumaPaths) -> Self {
        Self {
            running: false,
            paused: false,
            phase: "idle".to_string(),
            started_at: None,
            stopped_at: None,
            options: SyncServiceOptions::from_config(paths),
            total_ticks: 0,
            total_commits: 0,
            total_syncs: 0,
            last_tick_at: None,
            last_sync: None,
            last_error: None,
            pending_upload: false,
            pending_upload_commits: 0,
            pending_upload_sessions: 0,
            last_activity_at: None,
            last_upload_at: None,
            tracked_sessions_count: 0,
            last_sync_now_nonce: None,
            sse_active: false,
            upload_progress: None,
            pull_progress: None,
            last_pull_at: None,
            last_pull_sessions: None,
            last_pull_turns: None,
            remote_sessions_count: None,
            remote_devices_count: None,
            active_remote: None,
            in_flight_pull: InFlightPullMetrics::default(),
        }
    }

    fn to_daemon_state_json(&self) -> Value {
        let pid = if self.running {
            Some(std::process::id())
        } else {
            None
        };
        let state_file = DaemonStateFile {
            status: if self.running { "running" } else { "stopped" }.to_string(),
            pid,
            started_at: self.started_at.clone(),
            stopped_at: self.stopped_at.clone(),
            interval_ms: self.options.interval_seconds.saturating_mul(1000),
            remote_name: self.options.remote_name.clone(),
            auto_push: self.options.auto_push,
            total_ticks: self.total_ticks,
            total_commits: self.total_commits,
            total_syncs: self.total_syncs,
            last_tick_at: self.last_tick_at.clone(),
            last_sync: self.last_sync.clone(),
            last_error: self.last_error.clone(),
            phase: self.phase.clone(),
            paused: self.paused,
            idle_seconds: self.options.idle_seconds,
            pending_upload: self.pending_upload,
            pending_upload_commits: self.pending_upload_commits,
            pending_upload_sessions: self.pending_upload_sessions,
            last_activity_at: self.last_activity_at.clone(),
            last_upload_at: self.last_upload_at.clone(),
            tracked_sessions_count: self.tracked_sessions_count,
            last_sync_now_nonce: self.last_sync_now_nonce.clone(),
            sse_active: self.sse_active,
            upload_progress: self.upload_progress.clone(),
            pull_progress: self.pull_progress.clone(),
            last_pull_at: self.last_pull_at.clone(),
            last_pull_sessions: self.last_pull_sessions,
            last_pull_turns: self.last_pull_turns,
            remote_sessions_count: self.remote_sessions_count,
            remote_devices_count: self.remote_devices_count,
            active_remote: self.active_remote.clone(),
        };
        serde_json::to_value(state_file).unwrap_or(Value::Null)
    }

    fn to_status_report(&self, paths: &HumaPaths) -> DaemonStatusReport {
        DaemonStatusReport {
            running: self.running,
            stale_pid_cleaned: false,
            pid: if self.running {
                Some(std::process::id())
            } else {
                None
            },
            state: Some(self.to_daemon_state_json()),
            log_path: paths.v2_sync_log_path.to_string_lossy().into_owned(),
        }
    }
}

enum ControlMsg {
    ReloadConfig(SyncServiceOptions),
    SetPaused(bool),
    FsChanged,
    SseRemoteEvent {
        remote_name: String,
        event: ModeBSseEvent,
    },
    SyncNow {
        remote_name: Option<String>,
        auto_push: Option<bool>,
        reply: oneshot::Sender<IpcResult<DaemonSyncNowResponse>>,
    },
    Stop(oneshot::Sender<()>),
}

struct SseListenerHandle {
    fingerprint: ModeBSseFingerprint,
    cancel_tx: watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for SseListenerHandle {
    fn drop(&mut self) {
        let _ = self.cancel_tx.send(true);
        self.task.abort();
    }
}

struct RunningHandle {
    tx: mpsc::Sender<ControlMsg>,
    task: tokio::task::JoinHandle<()>,
}

/// In-process background tray sync service backed by a single Tokio task + TCC-safe `notify` watcher.
pub struct SyncService {
    paths: HumaPaths,
    engine: Arc<V2Engine>,
    state: Arc<RwLock<InnerState>>,
    handle: tokio::sync::Mutex<Option<RunningHandle>>,
    on_state_change: Mutex<Option<StateChangeCallback>>,
    on_sync_pulled: Mutex<Option<SyncPulledCallback>>,
    on_auto_mirror: Mutex<Option<AutoMirrorCallback>>,
    progress_gen: Arc<AtomicU64>,
    last_auto_maint: Mutex<HashMap<String, Instant>>,
    startup_catchup_delay: Duration,
    #[cfg(test)]
    cycle_fault_hook: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl SyncService {
    pub fn new(paths: HumaPaths, engine: Arc<V2Engine>) -> Self {
        let mut initial = InnerState::new(&paths);
        if paths.is_initialized() {
            if let Ok((remote_sessions, remote_devices)) = engine.count_remote_sessions() {
                initial.remote_sessions_count = Some(remote_sessions);
                initial.remote_devices_count = Some(remote_devices);
            }
        }
        Self {
            paths,
            engine,
            state: Arc::new(RwLock::new(initial)),
            handle: tokio::sync::Mutex::new(None),
            on_state_change: Mutex::new(None),
            on_sync_pulled: Mutex::new(None),
            on_auto_mirror: Mutex::new(None),
            progress_gen: Arc::new(AtomicU64::new(0)),
            last_auto_maint: Mutex::new(HashMap::new()),
            startup_catchup_delay: STARTUP_CATCHUP_DELAY,
            #[cfg(test)]
            cycle_fault_hook: Mutex::new(None),
        }
    }

    #[cfg(test)]
    pub fn with_startup_catchup_delay(mut self, delay: Duration) -> Self {
        self.startup_catchup_delay = delay;
        self
    }

    #[cfg(test)]
    pub fn set_cycle_fault_hook(&self, hook: Option<Arc<dyn Fn() + Send + Sync>>) {
        *self
            .cycle_fault_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = hook;
    }

    #[cfg(test)]
    pub async fn abort_run_loop_for_test(&self) {
        let mut guard = self.handle.lock().await;
        if let Some(h) = guard.as_mut() {
            h.task.abort();
            let _ = (&mut h.task).await;
        }
    }

    #[cfg(test)]
    pub async fn force_stale_phase_for_test(&self, phase: &str, active_remote: Option<String>) {
        let mut st = self.state.write().await;
        st.phase = phase.to_string();
        st.active_remote = active_remote;
    }

    /// Creates an RAII [`SyncPhaseResetGuard`] that automatically resets `"snapshotting"` /
    /// `"uploading"` state if dropped before being disarmed (e.g., on panic, cancel, or early return).
    pub fn phase_reset_guard(
        self: &Arc<Self>,
        remote_name: Option<String>,
    ) -> SyncPhaseResetGuard {
        SyncPhaseResetGuard {
            svc: Arc::clone(self),
            remote_name,
            armed: true,
        }
    }

    /// Returns `true` when `remote_name` has zero rows in `sync_cursors` (a newly-bound remote
    /// that has never pulled on this device yet).
    fn has_empty_sync_cursors(&self, remote_name: &str) -> bool {
        let Ok((db, _, _)) = self.engine.open_store() else {
            return false;
        };
        db.list_sync_cursors(remote_name)
            .map(|cursors| cursors.is_empty())
            .unwrap_or(false)
    }

    /// Determines whether startup or config-reload should schedule a fast catch-up sync
    /// (pending local outbox events OR an unpulled remote with empty `sync_cursors`).
    fn compute_catchup_reason(
        &self,
        paused: bool,
        opts: &SyncServiceOptions,
        pending_events: u64,
        pending_sessions: u64,
    ) -> Option<String> {
        if paused || !opts.auto_push {
            return None;
        }
        let rname = opts.remote_name.as_deref()?;
        if pending_events > 0 {
            return Some(format!(
                "pending outbox ({pending_events} events, {pending_sessions} sessions) for remote={rname}"
            ));
        }
        if self.has_empty_sync_cursors(rname) {
            return Some(format!(
                "no sync cursors recorded yet for remote={rname} (cold pull)"
            ));
        }
        None
    }

    /// Fallible lightweight SQLite query returning `(tracked_sessions, pending_events, pending_sessions)`
    /// for `remote_name` (or configured `defaultRemote`), without deserializing outbox payloads.
    fn try_query_pending_counts(&self, remote_name: Option<&str>) -> Option<(u64, u64, u64)> {
        let resolved = remote_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| {
                read_json_object(&self.paths.config_path)
                    .ok()
                    .and_then(|c| {
                        c.get("defaultRemote")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string)
                    })
            });
        let (db, _, _) = self.engine.open_store().ok()?;
        let tracked = db.count_sessions(None).ok()?;
        let (pending_events, pending_sessions) = match resolved.as_deref() {
            Some(r) => db.count_pending_outbox(r).ok()?,
            None => (0, 0),
        };
        Some((tracked, pending_events, pending_sessions))
    }

    /// Lightweight SQLite query returning `(tracked_sessions, pending_events, pending_sessions)`
    /// for `remote_name` (or configured `defaultRemote`), without deserializing outbox payloads.
    fn query_pending_counts(&self, remote_name: Option<&str>) -> (u64, u64, u64) {
        self.try_query_pending_counts(remote_name)
            .unwrap_or((0, 0, 0))
    }

    /// Fallible fast SQLite query on `read_conn` returning `(remote_sessions_count, remote_devices_count)`.
    fn try_query_remote_counts(&self) -> Option<(usize, usize)> {
        self.engine.count_remote_sessions().ok()
    }

    /// Best-effort opportunistic background maintenance for Mode A remotes: runs at most once per
    /// 24 hours per remote after a successful push, compacting ONLY when >= 16 WAL segments have
    /// accumulated and running 7-day grace-period GC. Non-blocking and never fails a sync cycle.
    async fn maybe_spawn_auto_maintenance(&self, remote_name: &str) {
        if self.state.read().await.paused {
            return;
        }
        if crate::remotes::is_mode_b_remote(&self.paths, Some(remote_name)).unwrap_or(true) {
            return;
        }

        let now = Instant::now();
        {
            let mut guard = self
                .last_auto_maint
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(prev) = guard.get(remote_name) {
                if now.duration_since(*prev) < AUTO_MAINT_INTERVAL {
                    return;
                }
            }
            guard.insert(remote_name.to_string(), now);
        }

        let paths = self.paths.clone();
        let state = Arc::clone(&self.state);
        let remote = remote_name.to_string();
        tokio::spawn(async move {
            if !paths.config_path.is_file() || state.read().await.paused {
                return;
            }
            let compact_res = crate::remotes::compact_remote(
                &paths,
                Some(&remote),
                false,
                AUTO_MAINT_MIN_WAL_SEGMENTS,
            )
            .await;
            if !paths.config_path.is_file() {
                return;
            }
            match compact_res {
                Ok(rep) => {
                    if rep.wal_segments_compacted > 0 {
                        append_sync_log(
                            &paths.v2_sync_log_path,
                            &format!(
                                "[auto-maint] remote={remote} compacted {} WAL segments ({} events, {} bytes, epoch={})",
                                rep.wal_segments_compacted,
                                rep.events_compacted,
                                rep.bytes_written,
                                rep.epoch_id.as_deref().unwrap_or("none")
                            ),
                        );
                    } else {
                        append_sync_log(
                            &paths.v2_sync_log_path,
                            &format!(
                                "[auto-maint] remote={remote} compact skipped (<{AUTO_MAINT_MIN_WAL_SEGMENTS} WAL segments)"
                            ),
                        );
                    }
                }
                Err(err) => {
                    append_sync_log(
                        &paths.v2_sync_log_path,
                        &format!(
                            "[auto-maint] remote={remote} compact skipped: {}",
                            format_ipc_error_readable(&err)
                        ),
                    );
                }
            }

            if !paths.config_path.is_file() || state.read().await.paused {
                return;
            }
            let gc_res = crate::remotes::gc_remote(
                &paths,
                Some(&remote),
                false,
                AUTO_MAINT_GC_GRACE_DAYS,
                true,
                true,
            )
            .await;
            if !paths.config_path.is_file() {
                return;
            }
            match gc_res {
                Ok(rep) => {
                    append_sync_log(
                        &paths.v2_sync_log_path,
                        &format!(
                            "[auto-maint] remote={remote} gc complete: wals_deleted={}, chunks_deleted={}, bytes_reclaimed={}, skipped_within_grace={}",
                            rep.wals_deleted,
                            rep.chunks_deleted,
                            rep.bytes_reclaimed,
                            rep.skipped_within_grace
                        ),
                    );
                }
                Err(err) => {
                    append_sync_log(
                        &paths.v2_sync_log_path,
                        &format!(
                            "[auto-maint] remote={remote} gc skipped: {}",
                            format_ipc_error_readable(&err)
                        ),
                    );
                }
            }
        });
    }

    /// Registers a state-change listener (used by `lib.rs` to emit `daemon:state-changed` and refresh tray).
    pub fn set_state_change_callback(&self, cb: StateChangeCallback) {
        if let Ok(mut guard) = self.on_state_change.lock() {
            *guard = Some(cb);
        }
    }

    /// Registers a live pull-commit listener (used by `lib.rs` to emit `sync:pulled` per wave).
    pub fn set_sync_pulled_callback(&self, cb: SyncPulledCallback) {
        if let Ok(mut guard) = self.on_sync_pulled.lock() {
            *guard = Some(cb);
        }
    }

    /// Registers an auto-mirror completion listener (used by `lib.rs` to emit
    /// `harnesses:changed` + `sessions:updated` whenever `mirrored_count > 0`).
    pub fn set_auto_mirror_callback(&self, cb: AutoMirrorCallback) {
        if let Ok(mut guard) = self.on_auto_mirror.lock() {
            *guard = Some(cb);
        }
    }

    fn notify_state_changed(&self, report: DaemonStatusReport) {
        if let Ok(guard) = self.on_state_change.lock() {
            if let Some(cb) = guard.as_ref() {
                cb(report);
            }
        }
    }

    fn notify_sync_pulled(&self, event: SyncPulledEvent) {
        if let Ok(guard) = self.on_sync_pulled.lock() {
            if let Some(cb) = guard.as_ref() {
                cb(event);
            }
        }
    }

    fn notify_auto_mirror(&self, report: AutoMirrorRunReport) {
        if let Ok(guard) = self.on_auto_mirror.lock() {
            if let Some(cb) = guard.as_ref() {
                cb(report);
            }
        }
    }

    /// Runs `V2Engine::run_auto_mirror_pass` inside a panic- and error-isolated boundary so
    /// mirroring failures NEVER disrupt or fail a sync cycle.
    pub async fn run_auto_mirror_isolated(&self) -> Option<AutoMirrorRunReport> {
        match std::panic::AssertUnwindSafe(
            self.engine
                .run_auto_mirror_pass(None, DEFAULT_AUTO_MIRROR_PER_CYCLE),
        )
        .catch_unwind()
        .await
        {
            Ok(Ok(rep)) => {
                if rep.mirrored_count > 0 || rep.failed_count > 0 {
                    append_sync_log(
                        &self.paths.v2_sync_log_path,
                        &format!(
                            "[auto-mirror] mirrored={} skipped={} failed={}",
                            rep.mirrored_count, rep.skipped_count, rep.failed_count
                        ),
                    );
                }
                if rep.mirrored_count > 0 {
                    self.notify_auto_mirror(rep.clone());
                }
                Some(rep)
            }
            Ok(Err(err)) => {
                append_sync_log(
                    &self.paths.v2_sync_log_path,
                    &format!(
                        "[auto-mirror] warning: {}",
                        format_ipc_error_readable(&err)
                    ),
                );
                None
            }
            Err(panic_payload) => {
                append_sync_log(
                    &self.paths.v2_sync_log_path,
                    &format!(
                        "[auto-mirror] panicked: {}",
                        format_panic_payload(panic_payload.as_ref())
                    ),
                );
                None
            }
        }
    }

    /// Returns current in-process status synchronously (async-safe via `RwLock`).
    pub async fn status(&self) -> DaemonStatusReport {
        let guard = self.state.read().await;
        guard.to_status_report(&self.paths)
    }

    /// Non-blocking snapshot for synchronous call sites (tray initialization, uninstall preview).
    pub fn status_blocking(&self) -> DaemonStatusReport {
        match self.state.try_read() {
            Ok(guard) => guard.to_status_report(&self.paths),
            Err(_) => DaemonStatusReport {
                running: false,
                stale_pid_cleaned: false,
                pid: None,
                state: None,
                log_path: self.paths.v2_sync_log_path.to_string_lossy().into_owned(),
            },
        }
    }

    /// Starts the in-process Tokio sync loop (idempotent if already running).
    pub async fn start(
        self: &Arc<Self>,
        interval_seconds: Option<f64>,
        idle_seconds: Option<f64>,
        remote_name: Option<String>,
        auto_push: Option<bool>,
    ) -> IpcResult<DaemonStatusReport> {
        if !self.paths.is_initialized() {
            return Err(IpcError::not_initialized(
                &self.paths.home.to_string_lossy(),
            ));
        }

        // Clear explicit user-stopped preference
        let mut prefs = load_desktop_prefs(&self.paths);
        if prefs.daemon_user_stopped {
            prefs.daemon_user_stopped = false;
            let _ = save_desktop_prefs(&self.paths, &prefs);
        }

        let mut opts = SyncServiceOptions::from_config(&self.paths);
        if let Some(iv) = interval_seconds {
            if iv.is_finite() && iv >= 1.0 {
                opts.interval_seconds = iv.round() as u64;
            }
        }
        if let Some(id) = idle_seconds {
            if id.is_finite() && id >= 0.0 {
                opts.idle_seconds = id.round() as u64;
            }
        }
        if let Some(remote) = remote_name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            opts.remote_name = Some(crate::paths::validate_remote_name(remote)?);
        }
        if let Some(ap) = auto_push {
            opts.auto_push = ap;
        }

        let mut handle_guard = self.handle.lock().await;
        if let Some(existing) = handle_guard.as_ref() {
            if !existing.task.is_finished() {
                let (tracked_count, pending_events, pending_sessions) =
                    self.query_pending_counts(opts.remote_name.as_deref());
                let remote_counts = self.try_query_remote_counts();
                {
                    let mut st = self.state.write().await;
                    st.options = opts.clone();
                    st.paused = false;
                    let in_flight = st
                        .active_remote
                        .as_deref()
                        .or(opts.remote_name.as_deref())
                        .is_some_and(|r| is_remote_sync_in_flight(&self.paths, r));
                    if !in_flight {
                        st.phase = "watching".to_string();
                    }
                    st.tracked_sessions_count = tracked_count;
                    st.pending_upload_commits = pending_events;
                    st.pending_upload_sessions = pending_sessions;
                    st.pending_upload = pending_events > 0;
                    if let Some((remote_sessions, remote_devices)) = remote_counts {
                        st.remote_sessions_count = Some(remote_sessions);
                        st.remote_devices_count = Some(remote_devices);
                    }
                }
                let _ = existing.tx.send(ControlMsg::ReloadConfig(opts)).await;
                let report = self.status().await;
                self.notify_state_changed(report.clone());
                return Ok(report);
            }
        }

        // Stop any stale external v1 daemon PID cleanly before starting in-process service
        stop_legacy_v1_daemon_if_present(&self.paths);

        let now = now_iso_string();
        let (tracked_count, pending_events, pending_sessions) =
            self.query_pending_counts(opts.remote_name.as_deref());
        let remote_counts = self.try_query_remote_counts();

        {
            let mut st = self.state.write().await;
            st.running = true;
            st.paused = false;
            st.phase = "watching".to_string();
            st.started_at = Some(now);
            st.stopped_at = None;
            st.options = opts.clone();
            st.last_error = None;
            st.tracked_sessions_count = tracked_count;
            st.pending_upload_commits = pending_events;
            st.pending_upload_sessions = pending_sessions;
            st.pending_upload = pending_events > 0;
            if let Some((remote_sessions, remote_devices)) = remote_counts {
                st.remote_sessions_count = Some(remote_sessions);
                st.remote_devices_count = Some(remote_devices);
            }
        }

        append_sync_log(
            &self.paths.v2_sync_log_path,
            &format!(
                "[service] started in-process v2 sync service (profile={}, interval={}s, idle={}s, auto_push={}, remote={}, pending_events={}, pending_sessions={})",
                opts.resource_profile,
                opts.interval_seconds,
                opts.idle_seconds,
                opts.auto_push,
                opts.remote_name.as_deref().unwrap_or("local-only"),
                pending_events,
                pending_sessions
            ),
        );

        let (tx, rx) = mpsc::channel::<ControlMsg>(64);
        let svc = Arc::clone(self);
        let tx_for_watcher = tx.clone();
        let task = tokio::spawn(async move {
            svc.run_loop(rx, tx_for_watcher, opts).await;
        });

        *handle_guard = Some(RunningHandle { tx, task });
        drop(handle_guard);

        let report = self.status().await;
        self.notify_state_changed(report.clone());
        Ok(report)
    }

    /// Gracefully stops and flushes the in-process Tokio sync loop.
    pub async fn stop(&self, mark_user_stopped: bool) -> IpcResult<DaemonStopResponse> {
        if mark_user_stopped {
            let mut prefs = load_desktop_prefs(&self.paths);
            prefs.daemon_user_stopped = true;
            let _ = save_desktop_prefs(&self.paths, &prefs);
        }

        // Also clean up any legacy v1 external daemon process if still alive
        stop_legacy_v1_daemon_if_present(&self.paths);

        let existing = {
            let mut guard = self.handle.lock().await;
            guard.take()
        };

        let was_running = if let Some(h) = existing {
            let (ack_tx, ack_rx) = oneshot::channel();
            let _ = h.tx.send(ControlMsg::Stop(ack_tx)).await;
            let _ = tokio::time::timeout(Duration::from_secs(3), ack_rx).await;
            if !h.task.is_finished() {
                h.task.abort();
            }
            true
        } else {
            self.state.read().await.running
        };

        {
            self.progress_gen.fetch_add(1, AtomicOrdering::SeqCst);
            let mut st = self.state.write().await;
            st.running = false;
            st.paused = false;
            st.sse_active = false;
            st.phase = "idle".to_string();
            st.upload_progress = None;
            st.pull_progress = None;
            st.active_remote = None;
            st.in_flight_pull = InFlightPullMetrics::default();
            st.stopped_at = Some(now_iso_string());
        }

        if was_running {
            append_sync_log(
                &self.paths.v2_sync_log_path,
                "[service] stopped in-process v2 sync service cleanly",
            );
        }

        let report = self.status().await;
        self.notify_state_changed(report);

        Ok(DaemonStopResponse {
            stopped: true,
            was_running,
            pid: if was_running {
                Some(std::process::id())
            } else {
                None
            },
        })
    }

    pub async fn pause(&self) -> IpcResult<DaemonControlResponse> {
        let report = {
            let mut st = self.state.write().await;
            st.paused = true;
            st.sse_active = false;
            if st.running {
                st.phase = "paused".to_string();
            }
            st.to_status_report(&self.paths)
        };
        {
            let guard = self.handle.lock().await;
            if let Some(h) = guard.as_ref() {
                let _ = h.tx.send(ControlMsg::SetPaused(true)).await;
            }
        }
        append_sync_log(&self.paths.v2_sync_log_path, "[service] auto-sync paused");
        self.notify_state_changed(report.clone());
        Ok(DaemonControlResponse {
            running: report.running,
            pid: report.pid,
            paused: true,
            state: report.state,
        })
    }

    pub async fn resume(&self) -> IpcResult<DaemonControlResponse> {
        let report = {
            let mut st = self.state.write().await;
            st.paused = false;
            if st.running {
                st.phase = "watching".to_string();
            }
            st.to_status_report(&self.paths)
        };
        {
            let guard = self.handle.lock().await;
            if let Some(h) = guard.as_ref() {
                let _ = h.tx.send(ControlMsg::SetPaused(false)).await;
            }
        }
        append_sync_log(&self.paths.v2_sync_log_path, "[service] auto-sync resumed");
        self.notify_state_changed(report.clone());
        Ok(DaemonControlResponse {
            running: report.running,
            pid: report.pid,
            paused: false,
            state: report.state,
        })
    }

    /// Returns `true` when the Mode B SSE live-notification child task is active.
    pub async fn is_sse_active(&self) -> bool {
        self.state.read().await.sse_active
    }

    async fn respawn_run_loop_locked(
        self: &Arc<Self>,
        handle_guard: &mut Option<RunningHandle>,
        opts: SyncServiceOptions,
    ) {
        if !self.paths.is_initialized() {
            *handle_guard = None;
            return;
        }
        let (tracked_count, pending_events, pending_sessions) =
            self.query_pending_counts(opts.remote_name.as_deref());
        let remote_counts = self.try_query_remote_counts();
        {
            let mut st = self.state.write().await;
            st.running = true;
            if st.phase == "snapshotting" || st.phase == "pulling" || st.phase == "uploading" {
                st.phase = "idle".to_string();
                st.active_remote = None;
                st.upload_progress = None;
                st.pull_progress = None;
                st.in_flight_pull = InFlightPullMetrics::default();
            } else if !st.paused && st.phase != "idle" {
                st.phase = "watching".to_string();
            }
            st.options = opts.clone();
            st.tracked_sessions_count = tracked_count;
            st.pending_upload_commits = pending_events;
            st.pending_upload_sessions = pending_sessions;
            st.pending_upload = pending_events > 0;
            if let Some((remote_sessions, remote_devices)) = remote_counts {
                st.remote_sessions_count = Some(remote_sessions);
                st.remote_devices_count = Some(remote_devices);
            }
        }
        append_sync_log(
            &self.paths.v2_sync_log_path,
            &format!(
                "[service] respawned in-process v2 sync service (profile={}, interval={}s, idle={}s, auto_push={}, remote={}, pending_events={}, pending_sessions={})",
                opts.resource_profile,
                opts.interval_seconds,
                opts.idle_seconds,
                opts.auto_push,
                opts.remote_name.as_deref().unwrap_or("local-only"),
                pending_events,
                pending_sessions
            ),
        );
        let (tx, rx) = mpsc::channel::<ControlMsg>(64);
        let svc = Arc::clone(self);
        let tx_for_watcher = tx.clone();
        let task = tokio::spawn(async move {
            svc.run_loop(rx, tx_for_watcher, opts).await;
        });
        *handle_guard = Some(RunningHandle { tx, task });
    }

    /// Reloads runtime options (`resourceProfile`, `idleSeconds`, `intervalSeconds`, `autoSync`, `defaultRemote`).
    /// Self-heals stale `"snapshotting"` / `"pulling"` / `"uploading"` phases when no remote sync is in flight,
    /// and respawns `run_loop` automatically if its stored task handle has unexpectedly finished.
    pub async fn reload_config_from_disk(self: &Arc<Self>) {
        let opts = SyncServiceOptions::from_config(&self.paths);
        let (tracked_count, pending_events, pending_sessions) =
            self.query_pending_counts(opts.remote_name.as_deref());
        let remote_counts = self.try_query_remote_counts();
        let mut stale_phase_healed = false;
        {
            let mut st = self.state.write().await;
            st.options = opts.clone();
            st.tracked_sessions_count = tracked_count;
            st.pending_upload_commits = pending_events;
            st.pending_upload_sessions = pending_sessions;
            st.pending_upload = pending_events > 0;
            if let Some((remote_sessions, remote_devices)) = remote_counts {
                st.remote_sessions_count = Some(remote_sessions);
                st.remote_devices_count = Some(remote_devices);
            }

            let in_flight = st
                .active_remote
                .as_deref()
                .or(opts.remote_name.as_deref())
                .is_some_and(|r| is_remote_sync_in_flight(&self.paths, r));
            if !in_flight
                && (st.phase == "snapshotting" || st.phase == "pulling" || st.phase == "uploading")
            {
                self.progress_gen.fetch_add(1, AtomicOrdering::SeqCst);
                st.phase = "idle".to_string();
                st.active_remote = None;
                st.upload_progress = None;
                st.pull_progress = None;
                st.in_flight_pull = InFlightPullMetrics::default();
                stale_phase_healed = true;
            }
        }
        if stale_phase_healed {
            append_sync_log(
                &self.paths.v2_sync_log_path,
                "[service] cleared stale in-progress phase during config reload (no sync in flight)",
            );
        }

        let mut guard = self.handle.lock().await;
        match guard.as_ref() {
            Some(h) if !h.task.is_finished() => {
                if h.tx
                    .send(ControlMsg::ReloadConfig(opts.clone()))
                    .await
                    .is_err()
                {
                    append_sync_log(
                        &self.paths.v2_sync_log_path,
                        "[service] sync loop channel closed during config reload; respawning run_loop",
                    );
                    self.respawn_run_loop_locked(&mut guard, opts).await;
                }
            }
            Some(_) => {
                append_sync_log(
                    &self.paths.v2_sync_log_path,
                    "[service] detected dead sync loop task during config reload; respawning run_loop",
                );
                self.respawn_run_loop_locked(&mut guard, opts).await;
            }
            None => {}
        }
        drop(guard);

        let report = self.status().await;
        self.notify_state_changed(report);
    }

    fn apply_pull_progress_update(
        &self,
        st: &mut InnerState,
        report_progress: PullProgressReport,
        refreshed_pending: Option<(u64, u64, u64)>,
        refreshed_remote: Option<(usize, usize)>,
        emitted_sessions: Option<usize>,
    ) -> DaemonStatusReport {
        if let Some((tracked, pending_commits, pending_sessions)) = refreshed_pending {
            st.tracked_sessions_count = tracked;
            st.pending_upload_commits = pending_commits;
            st.pending_upload_sessions = pending_sessions;
            st.pending_upload = pending_commits > 0;
        }
        if let Some((remote_sessions, remote_devices)) = refreshed_remote {
            st.remote_sessions_count = Some(remote_sessions);
            st.remote_devices_count = Some(remote_devices);
        }
        let pulled_sessions_advanced =
            report_progress.pulled_sessions > st.in_flight_pull.pulled_sessions;
        let pulled_turns_advanced = report_progress.pulled_turns > st.in_flight_pull.pulled_turns;
        st.in_flight_pull.pulled_sessions = st
            .in_flight_pull
            .pulled_sessions
            .max(report_progress.pulled_sessions);
        st.in_flight_pull.pulled_turns = st
            .in_flight_pull
            .pulled_turns
            .max(report_progress.pulled_turns);
        st.in_flight_pull.completed_waves = st
            .in_flight_pull
            .completed_waves
            .max(report_progress.completed_waves);
        st.in_flight_pull.total_waves = st
            .in_flight_pull
            .total_waves
            .max(report_progress.total_waves);
        if let Some(emitted) = emitted_sessions {
            st.in_flight_pull.emitted_pulled_sessions =
                st.in_flight_pull.emitted_pulled_sessions.max(emitted);
        }
        if pulled_sessions_advanced || pulled_turns_advanced {
            st.last_pull_at = Some(now_iso_string());
            st.last_pull_sessions = Some(st.in_flight_pull.pulled_sessions);
            st.last_pull_turns = Some(st.in_flight_pull.pulled_turns);
        }
        st.phase = "pulling".to_string();
        st.active_remote = Some(report_progress.remote_name.clone());
        st.upload_progress = None;
        st.pull_progress = Some(report_progress);
        st.to_status_report(&self.paths)
    }

    /// Builds a throttled (~150ms + immediate emit on stage/wave boundaries or newly committed
    /// sessions) [`PullProgressCallback`] that sets `phase = "pulling"`, updates `pullProgress`,
    /// logs per-wave progress to `sync.log`, emits `daemon:state-changed`, and emits `sync:pulled`
    /// whenever `pulled_sessions` advances so the UI updates live during cold pulls.
    pub fn make_pull_progress_callback(
        self: &Arc<Self>,
        remote_name: String,
        generation: u64,
    ) -> PullProgressCallback {
        let svc = Arc::clone(self);
        let throttle = Arc::new(Mutex::new(PullProgressThrottleState::default()));
        Arc::new(move |progress: PullProgress| {
            if svc.progress_gen.load(AtomicOrdering::SeqCst) != generation {
                return;
            }
            let now = Instant::now();
            let Some((should_refresh_counts, should_log_wave, pulled_event)) = ({
                let mut t = throttle
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let stage_changed = t.last_stage != progress.stage;
                let wave_changed = t.last_completed_waves != progress.completed_waves;
                let objects_changed = t.last_completed_objects != progress.completed_objects;
                let sessions_advanced = progress.pulled_sessions > t.last_emitted_pulled_sessions;
                let turns_advanced = progress.pulled_turns > t.last_pulled_turns;
                let finished = (progress.total_waves > 0
                    && progress.completed_waves >= progress.total_waves)
                    || (progress.total_objects > 0
                        && progress.completed_objects >= progress.total_objects);
                let interval_elapsed = t
                    .last_emit
                    .is_none_or(|prev| now.duration_since(prev) >= PULL_PROGRESS_THROTTLE);

                if stage_changed
                    || wave_changed
                    || sessions_advanced
                    || finished
                    || interval_elapsed
                    || (objects_changed && t.last_emit.is_none())
                {
                    let log_wave = progress.completed_waves > t.last_logged_wave;
                    if log_wave {
                        t.last_logged_wave = progress.completed_waves;
                    }
                    let ev = if sessions_advanced {
                        t.last_emitted_pulled_sessions = progress.pulled_sessions;
                        Some(SyncPulledEvent {
                            remote_name: remote_name.clone(),
                            pulled_sessions: progress.pulled_sessions,
                            pulled_turns: progress.pulled_turns,
                            completed_waves: progress.completed_waves,
                            total_waves: progress.total_waves,
                        })
                    } else {
                        None
                    };
                    let refresh_counts =
                        wave_changed || sessions_advanced || turns_advanced || finished;
                    t.last_emit = Some(now);
                    t.last_stage = progress.stage.clone();
                    t.last_completed_waves = progress.completed_waves;
                    t.last_completed_objects = progress.completed_objects;
                    t.last_pulled_sessions = progress.pulled_sessions;
                    t.last_pulled_turns = progress.pulled_turns;
                    Some((refresh_counts, log_wave, ev))
                } else {
                    None
                }
            }) else {
                return;
            };

            let report_progress = PullProgressReport::from_storage(remote_name.clone(), progress);
            if should_log_wave {
                append_sync_log(
                    &svc.paths.v2_sync_log_path,
                    &format!(
                        "[pull] remote={} wave={}/{} stage={} objects={}/{} bytes={}/{} pulled_events={} pulled_sessions={} pulled_turns={} remote_devices={}",
                        report_progress.remote_name,
                        report_progress.completed_waves,
                        report_progress.total_waves,
                        report_progress.stage,
                        report_progress.completed_objects,
                        report_progress.total_objects,
                        report_progress.downloaded_bytes,
                        report_progress.total_bytes,
                        report_progress.pulled_events,
                        report_progress.pulled_sessions,
                        report_progress.pulled_turns,
                        report_progress.remote_devices,
                    ),
                );
            }

            let refreshed_pending = if should_refresh_counts {
                svc.try_query_pending_counts(Some(report_progress.remote_name.as_str()))
            } else {
                None
            };
            let refreshed_remote = if should_refresh_counts {
                svc.try_query_remote_counts()
            } else {
                None
            };

            if let Ok(mut st) = svc.state.try_write() {
                if svc.progress_gen.load(AtomicOrdering::SeqCst) != generation {
                    return;
                }
                let status = svc.apply_pull_progress_update(
                    &mut st,
                    report_progress,
                    refreshed_pending,
                    refreshed_remote,
                    pulled_event.as_ref().map(|e| e.pulled_sessions),
                );
                drop(st);
                svc.notify_state_changed(status);
                if let Some(ev) = pulled_event {
                    svc.notify_sync_pulled(ev);
                }
            } else if let Ok(handle) = tokio::runtime::Handle::try_current() {
                let svc_async = Arc::clone(&svc);
                handle.spawn(async move {
                    let mut st = svc_async.state.write().await;
                    if svc_async.progress_gen.load(AtomicOrdering::SeqCst) != generation {
                        return;
                    }
                    let status = svc_async.apply_pull_progress_update(
                        &mut st,
                        report_progress,
                        refreshed_pending,
                        refreshed_remote,
                        pulled_event.as_ref().map(|e| e.pulled_sessions),
                    );
                    drop(st);
                    svc_async.notify_state_changed(status);
                    if let Some(ev) = pulled_event {
                        svc_async.notify_sync_pulled(ev);
                    }
                });
            }
        })
    }

    fn apply_upload_progress_update(
        &self,
        st: &mut InnerState,
        report_progress: UploadProgressReport,
        refreshed_counts: Option<(u64, u64, u64)>,
        refreshed_remote: Option<(usize, usize)>,
    ) -> (DaemonStatusReport, bool) {
        let mut pending_decreased = false;
        if let Some((tracked, pending_commits, pending_sessions)) = refreshed_counts {
            if pending_commits < st.pending_upload_commits {
                pending_decreased = true;
                st.last_upload_at = Some(now_iso_string());
            }
            st.tracked_sessions_count = tracked;
            st.pending_upload_commits = pending_commits;
            st.pending_upload_sessions = pending_sessions;
            st.pending_upload = pending_commits > 0;
        }
        if let Some((remote_sessions, remote_devices)) = refreshed_remote {
            st.remote_sessions_count = Some(remote_sessions);
            st.remote_devices_count = Some(remote_devices);
        }
        if st.phase == "pulling" || st.pull_progress.is_some() {
            st.pull_progress = None;
            st.last_pull_at = Some(now_iso_string());
            st.last_pull_sessions = Some(st.in_flight_pull.pulled_sessions);
            st.last_pull_turns = Some(st.in_flight_pull.pulled_turns);
        }
        st.phase = "uploading".to_string();
        st.active_remote = Some(report_progress.remote_name.clone());
        st.upload_progress = Some(report_progress);
        (st.to_status_report(&self.paths), pending_decreased)
    }

    /// Builds a throttled (~300ms + always on stage/wave boundaries) [`PushProgressCallback`]
    /// that streams live `uploadProgress` updates into `DaemonState`, refreshes pending SQLite
    /// session/commit counts on stage/wave transitions, updates `lastUploadAt` and invalidates
    /// `quota-cache.json` as waves commit, and emits `daemon:state-changed`.
    pub fn make_upload_progress_callback(
        self: &Arc<Self>,
        remote_name: String,
        generation: u64,
    ) -> PushProgressCallback {
        let svc = Arc::clone(self);
        let throttle = Arc::new(Mutex::new(ProgressThrottleState::default()));
        Arc::new(move |progress: PushProgress| {
            if svc.progress_gen.load(AtomicOrdering::SeqCst) != generation {
                return;
            }
            let now = Instant::now();
            let Some((should_refresh_counts, should_invalidate_quota)) = ({
                let mut t = throttle
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let stage_changed = t.last_stage != progress.stage;
                let wave_changed = t.last_wave_index != progress.wave_index;
                let objects_changed = t.last_completed_objects != progress.completed_objects;
                let events_changed = t.last_completed_events != progress.completed_events;
                let finished = (progress.total_objects > 0
                    && progress.completed_objects >= progress.total_objects)
                    || (progress.total_events > 0
                        && progress.completed_events >= progress.total_events);
                let interval_elapsed = t
                    .last_emit
                    .is_none_or(|prev| now.duration_since(prev) >= UPLOAD_PROGRESS_THROTTLE);
                if stage_changed
                    || wave_changed
                    || objects_changed
                    || events_changed
                    || finished
                    || interval_elapsed
                {
                    let wave_advanced_past_first = wave_changed && progress.wave_index > 1;
                    let refresh_counts = stage_changed
                        || wave_changed
                        || objects_changed
                        || events_changed
                        || finished
                        || progress.stage == "committing";
                    t.last_emit = Some(now);
                    t.last_stage = progress.stage.clone();
                    t.last_wave_index = progress.wave_index;
                    t.last_completed_objects = progress.completed_objects;
                    t.last_completed_events = progress.completed_events;
                    Some((refresh_counts, wave_advanced_past_first || finished))
                } else {
                    None
                }
            }) else {
                return;
            };

            let mut report_progress = UploadProgressReport::from(progress);
            if report_progress.remote_name.trim().is_empty() {
                report_progress.remote_name = remote_name.clone();
            }
            let effective_remote = report_progress.remote_name.clone();

            let refreshed_counts = if should_refresh_counts {
                svc.try_query_pending_counts(Some(effective_remote.as_str()))
            } else {
                None
            };
            let refreshed_remote = if should_refresh_counts {
                svc.try_query_remote_counts()
            } else {
                None
            };

            if let Ok(mut st) = svc.state.try_write() {
                if svc.progress_gen.load(AtomicOrdering::SeqCst) != generation {
                    return;
                }
                let (status, pending_decreased) = svc.apply_upload_progress_update(
                    &mut st,
                    report_progress,
                    refreshed_counts,
                    refreshed_remote,
                );
                drop(st);
                if should_invalidate_quota || pending_decreased {
                    crate::remotes::invalidate_quota_cache(&svc.paths, &effective_remote);
                }
                svc.notify_state_changed(status);
            } else if let Ok(handle) = tokio::runtime::Handle::try_current() {
                let svc_async = Arc::clone(&svc);
                handle.spawn(async move {
                    let mut st = svc_async.state.write().await;
                    if svc_async.progress_gen.load(AtomicOrdering::SeqCst) != generation {
                        return;
                    }
                    let (status, pending_decreased) = svc_async.apply_upload_progress_update(
                        &mut st,
                        report_progress,
                        refreshed_counts,
                        refreshed_remote,
                    );
                    drop(st);
                    if should_invalidate_quota || pending_decreased {
                        crate::remotes::invalidate_quota_cache(
                            &svc_async.paths,
                            &effective_remote,
                        );
                    }
                    svc_async.notify_state_changed(status);
                });
            }
        })
    }

    /// Marks the beginning of a manual remote sync (`git_sync`) in `DaemonState`.
    pub async fn begin_manual_remote_sync(&self, remote_name: &str, phase: &str) -> u64 {
        let gen = self.progress_gen.fetch_add(1, AtomicOrdering::SeqCst) + 1;
        let report = {
            let mut st = self.state.write().await;
            st.phase = phase.to_string();
            st.active_remote = Some(remote_name.to_string());
            st.upload_progress = None;
            st.pull_progress = None;
            st.in_flight_pull = InFlightPullMetrics::default();
            st.last_error = None;
            st.to_status_report(&self.paths)
        };
        self.notify_state_changed(report);
        gen
    }

    /// Transitions an active manual remote sync or manual `git_pull` into `"pulling"` with a
    /// fresh progress generation.
    pub async fn set_manual_remote_pulling(&self, remote_name: &str) -> u64 {
        let gen = self.progress_gen.fetch_add(1, AtomicOrdering::SeqCst) + 1;
        let (tracked_count, pending_count, pending_sessions) =
            self.query_pending_counts(Some(remote_name));
        let remote_counts = self.try_query_remote_counts();
        let report = {
            let mut st = self.state.write().await;
            st.phase = "pulling".to_string();
            st.active_remote = Some(remote_name.to_string());
            st.pull_progress = None;
            st.upload_progress = None;
            st.in_flight_pull = InFlightPullMetrics::default();
            st.last_error = None;
            st.tracked_sessions_count = tracked_count;
            st.pending_upload_commits = pending_count;
            st.pending_upload_sessions = pending_sessions;
            st.pending_upload = pending_count > 0;
            if let Some((remote_sessions, remote_devices)) = remote_counts {
                st.remote_sessions_count = Some(remote_sessions);
                st.remote_devices_count = Some(remote_devices);
            }
            st.to_status_report(&self.paths)
        };
        self.notify_state_changed(report);
        gen
    }

    /// Transitions an active manual remote sync into `"uploading"` with a fresh progress generation.
    pub async fn set_manual_remote_uploading(&self, remote_name: &str) -> u64 {
        let gen = self.progress_gen.fetch_add(1, AtomicOrdering::SeqCst) + 1;
        let (tracked_count, pending_count, pending_sessions) =
            self.query_pending_counts(Some(remote_name));
        let remote_counts = self.try_query_remote_counts();
        let report = {
            let mut st = self.state.write().await;
            st.phase = "uploading".to_string();
            st.active_remote = Some(remote_name.to_string());
            st.pull_progress = None;
            st.last_error = None;
            st.tracked_sessions_count = tracked_count;
            st.pending_upload_commits = pending_count;
            st.pending_upload_sessions = pending_sessions;
            st.pending_upload = pending_count > 0;
            if let Some((remote_sessions, remote_devices)) = remote_counts {
                st.remote_sessions_count = Some(remote_sessions);
                st.remote_devices_count = Some(remote_devices);
            }
            st.to_status_report(&self.paths)
        };
        self.notify_state_changed(report);
        gen
    }

    /// Finalizes a manual remote pull (`git_pull`), clearing `pullProgress` and `activeRemote`,
    /// recording pull metrics + remote SQLite counts, emitting a final `sync:pulled` event if
    /// new sessions committed, and emitting `daemon:state-changed`.
    pub async fn finish_manual_remote_pull(
        &self,
        remote_name: &str,
        outcome: Result<&PullReport, &IpcError>,
    ) -> PullCompletionStats {
        self.progress_gen.fetch_add(1, AtomicOrdering::SeqCst);
        let now = now_iso_string();
        let (tracked_count, pending_count, pending_sessions) =
            self.query_pending_counts(Some(remote_name));
        let remote_counts = self.try_query_remote_counts();

        let (report, stats, final_pulled_event) = match outcome {
            Ok(rep) => {
                let mut st = self.state.write().await;
                let pulled_sessions = st
                    .in_flight_pull
                    .pulled_sessions
                    .max(if rep.events_pulled > 0 {
                        rep.heads_advanced
                    } else {
                        0
                    });
                let pulled_turns = rep.turns_indexed.max(st.in_flight_pull.pulled_turns);
                let completed_waves = st
                    .in_flight_pull
                    .completed_waves
                    .max(usize::from(pulled_sessions > 0));
                let total_waves = st.in_flight_pull.total_waves.max(completed_waves);
                let final_ev = if pulled_sessions > st.in_flight_pull.emitted_pulled_sessions {
                    Some(SyncPulledEvent {
                        remote_name: remote_name.to_string(),
                        pulled_sessions,
                        pulled_turns,
                        completed_waves,
                        total_waves,
                    })
                } else {
                    None
                };

                let pulled = rep.events_pulled > 0 || pulled_sessions > 0;
                let summary_json = json!({
                    "at": now,
                    "timestamp": now,
                    "ok": true,
                    "trigger": "manual-pull",
                    "ingestedCreated": 0,
                    "ingestedUpdated": 0,
                    "turnsAdded": 0,
                    "artifactsWritten": 0,
                    "committed": false,
                    "commitSha": Value::Null,
                    "remoteName": remote_name,
                    "pushed": false,
                    "pulled": pulled,
                    "eventsPulled": rep.events_pulled,
                    "pulledSessions": pulled_sessions,
                    "pulledTurns": pulled_turns,
                    "turnsIndexed": rep.turns_indexed,
                    "diverged": false,
                    "error": Value::Null,
                });
                append_sync_log(
                    &self.paths.v2_sync_log_path,
                    &format!(
                        "[pull] manual remote={remote_name} pulled={} events (sessions={}, turns={}, snapshots={})",
                        rep.events_pulled, pulled_sessions, pulled_turns, rep.snapshots_indexed
                    ),
                );

                st.total_syncs += 1;
                st.last_tick_at = Some(now.clone());
                st.last_pull_at = Some(now);
                st.last_pull_sessions = Some(pulled_sessions);
                st.last_pull_turns = Some(pulled_turns);
                st.tracked_sessions_count = tracked_count;
                st.pending_upload_commits = pending_count;
                st.pending_upload_sessions = pending_sessions;
                st.pending_upload = pending_count > 0;
                if let Some((remote_sessions, remote_devices)) = remote_counts {
                    st.remote_sessions_count = Some(remote_sessions);
                    st.remote_devices_count = Some(remote_devices);
                }
                st.last_sync = Some(summary_json);
                st.last_error = None;
                st.in_flight_pull = InFlightPullMetrics::default();
                if st.active_remote.as_deref() == Some(remote_name) {
                    st.active_remote = None;
                    st.pull_progress = None;
                    st.upload_progress = None;
                } else if st
                    .pull_progress
                    .as_ref()
                    .is_some_and(|p| p.remote_name == remote_name)
                {
                    st.pull_progress = None;
                }
                if st.active_remote.is_none() {
                    st.phase = resting_phase(&st, false);
                }
                (
                    st.to_status_report(&self.paths),
                    PullCompletionStats {
                        pulled_sessions,
                        pulled_turns,
                    },
                    final_ev,
                )
            }
            Err(err) => {
                let clean_err = format_ipc_error_readable(err);
                let mut st = self.state.write().await;
                let partial_sessions = st.in_flight_pull.pulled_sessions;
                let partial_turns = st.in_flight_pull.pulled_turns;
                let completed_waves = st.in_flight_pull.completed_waves;
                let total_waves = st.in_flight_pull.total_waves;
                let final_ev = if partial_sessions > st.in_flight_pull.emitted_pulled_sessions {
                    Some(SyncPulledEvent {
                        remote_name: remote_name.to_string(),
                        pulled_sessions: partial_sessions,
                        pulled_turns: partial_turns,
                        completed_waves,
                        total_waves,
                    })
                } else {
                    None
                };

                let summary_json = json!({
                    "at": now,
                    "timestamp": now,
                    "ok": false,
                    "trigger": "manual-pull",
                    "ingestedCreated": 0,
                    "ingestedUpdated": 0,
                    "turnsAdded": 0,
                    "artifactsWritten": 0,
                    "committed": false,
                    "commitSha": Value::Null,
                    "remoteName": remote_name,
                    "pushed": false,
                    "pulled": partial_sessions > 0,
                    "pulledSessions": partial_sessions,
                    "pulledTurns": partial_turns,
                    "diverged": false,
                    "error": clean_err,
                });
                append_sync_log(
                    &self.paths.v2_sync_log_path,
                    &format!("[pull] manual remote={remote_name} error: {clean_err}"),
                );
                if partial_sessions > 0 || partial_turns > 0 {
                    st.last_pull_at = Some(now.clone());
                    st.last_pull_sessions = Some(partial_sessions);
                    st.last_pull_turns = Some(partial_turns);
                }
                st.last_tick_at = Some(now);
                st.tracked_sessions_count = tracked_count;
                st.pending_upload_commits = pending_count;
                st.pending_upload_sessions = pending_sessions;
                st.pending_upload = pending_count > 0;
                if let Some((remote_sessions, remote_devices)) = remote_counts {
                    st.remote_sessions_count = Some(remote_sessions);
                    st.remote_devices_count = Some(remote_devices);
                }
                st.last_sync = Some(summary_json);
                st.last_error = Some(clean_err);
                st.in_flight_pull = InFlightPullMetrics::default();
                if st.active_remote.as_deref() == Some(remote_name) {
                    st.active_remote = None;
                    st.pull_progress = None;
                    st.upload_progress = None;
                } else if st
                    .pull_progress
                    .as_ref()
                    .is_some_and(|p| p.remote_name == remote_name)
                {
                    st.pull_progress = None;
                }
                if st.active_remote.is_none() {
                    st.phase = "error".to_string();
                }
                (
                    st.to_status_report(&self.paths),
                    PullCompletionStats {
                        pulled_sessions: partial_sessions,
                        pulled_turns: partial_turns,
                    },
                    final_ev,
                )
            }
        };

        self.notify_state_changed(report);
        if let Some(ev) = final_pulled_event {
            self.notify_sync_pulled(ev);
        }
        if stats.pulled_sessions > 0 && self.engine.has_auto_mirror_enabled_harnesses() {
            self.run_auto_mirror_isolated().await;
        }
        stats
    }

    /// Finalizes a manual remote sync (`git_sync`), clearing `pullProgress`, `uploadProgress`, and
    /// `activeRemote`, recording either the successful sync summary or clean readable error,
    /// updating pull/upload/remote metrics, and emitting `daemon:state-changed` + `sync:pulled`.
    pub async fn finish_manual_remote_sync(
        &self,
        remote_name: &str,
        outcome: Result<&BidirectionalSyncReport, &IpcError>,
    ) -> PullCompletionStats {
        self.progress_gen.fetch_add(1, AtomicOrdering::SeqCst);
        let now = now_iso_string();
        let (tracked_count, pending_count, pending_sessions) =
            self.query_pending_counts(Some(remote_name));
        let remote_counts = self.try_query_remote_counts();

        let mut should_spawn_auto_maint = false;
        let (report, stats, final_pulled_event) = match outcome {
            Ok(rep) => {
                let pushed = rep.push.events_pushed > 0 || rep.push.wire_bytes_uploaded > 0;
                if pushed {
                    crate::remotes::invalidate_quota_cache(&self.paths, remote_name);
                }
                if rep.push.events_pushed > 0 {
                    should_spawn_auto_maint = true;
                }
                let mut st = self.state.write().await;
                let pulled_sessions = st
                    .in_flight_pull
                    .pulled_sessions
                    .max(if rep.pull.events_pulled > 0 {
                        rep.pull.heads_advanced
                    } else {
                        0
                    });
                let pulled_turns = rep.pull.turns_indexed.max(st.in_flight_pull.pulled_turns);
                let completed_waves = st
                    .in_flight_pull
                    .completed_waves
                    .max(usize::from(pulled_sessions > 0));
                let total_waves = st.in_flight_pull.total_waves.max(completed_waves);
                let final_ev = if pulled_sessions > st.in_flight_pull.emitted_pulled_sessions {
                    Some(SyncPulledEvent {
                        remote_name: remote_name.to_string(),
                        pulled_sessions,
                        pulled_turns,
                        completed_waves,
                        total_waves,
                    })
                } else {
                    None
                };
                let pulled = rep.pull.events_pulled > 0 || pulled_sessions > 0;

                let summary_json = json!({
                    "at": now,
                    "timestamp": now,
                    "ok": true,
                    "trigger": "manual",
                    "ingestedCreated": 0,
                    "ingestedUpdated": 0,
                    "turnsAdded": 0,
                    "artifactsWritten": 0,
                    "committed": false,
                    "commitSha": Value::Null,
                    "remoteName": remote_name,
                    "pushed": pushed,
                    "pulled": pulled,
                    "eventsPulled": rep.pull.events_pulled,
                    "pulledSessions": pulled_sessions,
                    "pulledTurns": pulled_turns,
                    "turnsIndexed": rep.pull.turns_indexed,
                    "diverged": false,
                    "error": Value::Null,
                });
                append_sync_log(
                    &self.paths.v2_sync_log_path,
                    &format!(
                        "[sync] manual remote={remote_name} pulled={} events (sessions={}, turns={}) pushed={} events (packs={}, chunks={})",
                        rep.pull.events_pulled,
                        pulled_sessions,
                        pulled_turns,
                        rep.push.events_pushed,
                        rep.push.packs_uploaded,
                        rep.push.chunks_uploaded
                    ),
                );
                st.total_syncs += 1;
                st.last_tick_at = Some(now.clone());
                st.last_pull_at = Some(now.clone());
                st.last_pull_sessions = Some(pulled_sessions);
                st.last_pull_turns = Some(pulled_turns);
                if pushed {
                    st.last_upload_at = Some(now);
                }
                st.tracked_sessions_count = tracked_count;
                st.pending_upload_commits = pending_count;
                st.pending_upload_sessions = pending_sessions;
                st.pending_upload = pending_count > 0;
                if let Some((remote_sessions, remote_devices)) = remote_counts {
                    st.remote_sessions_count = Some(remote_sessions);
                    st.remote_devices_count = Some(remote_devices);
                }
                st.last_sync = Some(summary_json);
                st.last_error = None;
                st.in_flight_pull = InFlightPullMetrics::default();
                if st.active_remote.as_deref() == Some(remote_name) {
                    st.active_remote = None;
                    st.upload_progress = None;
                    st.pull_progress = None;
                } else {
                    if st
                        .upload_progress
                        .as_ref()
                        .is_some_and(|p| p.remote_name == remote_name)
                    {
                        st.upload_progress = None;
                    }
                    if st
                        .pull_progress
                        .as_ref()
                        .is_some_and(|p| p.remote_name == remote_name)
                    {
                        st.pull_progress = None;
                    }
                }
                if st.active_remote.is_none() {
                    st.phase = resting_phase(&st, false);
                }
                (
                    st.to_status_report(&self.paths),
                    PullCompletionStats {
                        pulled_sessions,
                        pulled_turns,
                    },
                    final_ev,
                )
            }
            Err(err) => {
                let clean_err = format_ipc_error_readable(err);
                let mut st = self.state.write().await;
                let partial_sessions = st.in_flight_pull.pulled_sessions;
                let partial_turns = st.in_flight_pull.pulled_turns;
                let completed_waves = st.in_flight_pull.completed_waves;
                let total_waves = st.in_flight_pull.total_waves;
                let final_ev = if partial_sessions > st.in_flight_pull.emitted_pulled_sessions {
                    Some(SyncPulledEvent {
                        remote_name: remote_name.to_string(),
                        pulled_sessions: partial_sessions,
                        pulled_turns: partial_turns,
                        completed_waves,
                        total_waves,
                    })
                } else {
                    None
                };

                let summary_json = json!({
                    "at": now,
                    "timestamp": now,
                    "ok": false,
                    "trigger": "manual",
                    "ingestedCreated": 0,
                    "ingestedUpdated": 0,
                    "turnsAdded": 0,
                    "artifactsWritten": 0,
                    "committed": false,
                    "commitSha": Value::Null,
                    "remoteName": remote_name,
                    "pushed": false,
                    "pulled": partial_sessions > 0,
                    "pulledSessions": partial_sessions,
                    "pulledTurns": partial_turns,
                    "diverged": false,
                    "error": clean_err,
                });
                append_sync_log(
                    &self.paths.v2_sync_log_path,
                    &format!("[sync] manual remote={remote_name} error: {clean_err}"),
                );
                let partial_committed = pending_count < st.pending_upload_commits;
                if partial_committed {
                    crate::remotes::invalidate_quota_cache(&self.paths, remote_name);
                    st.last_upload_at = Some(now.clone());
                }
                if partial_sessions > 0 || partial_turns > 0 {
                    st.last_pull_at = Some(now.clone());
                    st.last_pull_sessions = Some(partial_sessions);
                    st.last_pull_turns = Some(partial_turns);
                }
                st.last_tick_at = Some(now);
                st.tracked_sessions_count = tracked_count;
                st.pending_upload_commits = pending_count;
                st.pending_upload_sessions = pending_sessions;
                st.pending_upload = pending_count > 0;
                if let Some((remote_sessions, remote_devices)) = remote_counts {
                    st.remote_sessions_count = Some(remote_sessions);
                    st.remote_devices_count = Some(remote_devices);
                }
                st.last_sync = Some(summary_json);
                st.last_error = Some(clean_err);
                st.in_flight_pull = InFlightPullMetrics::default();
                if st.active_remote.as_deref() == Some(remote_name) {
                    st.active_remote = None;
                    st.upload_progress = None;
                    st.pull_progress = None;
                } else {
                    if st
                        .upload_progress
                        .as_ref()
                        .is_some_and(|p| p.remote_name == remote_name)
                    {
                        st.upload_progress = None;
                    }
                    if st
                        .pull_progress
                        .as_ref()
                        .is_some_and(|p| p.remote_name == remote_name)
                    {
                        st.pull_progress = None;
                    }
                }
                if st.active_remote.is_none() {
                    st.phase = "error".to_string();
                }
                (
                    st.to_status_report(&self.paths),
                    PullCompletionStats {
                        pulled_sessions: partial_sessions,
                        pulled_turns: partial_turns,
                    },
                    final_ev,
                )
            }
        };

        self.notify_state_changed(report);
        if let Some(ev) = final_pulled_event {
            self.notify_sync_pulled(ev);
        }

        if should_spawn_auto_maint {
            self.maybe_spawn_auto_maintenance(remote_name).await;
        }
        if stats.pulled_sessions > 0 && self.engine.has_auto_mirror_enabled_harnesses() {
            self.run_auto_mirror_isolated().await;
        }
        stats
    }

    /// Triggers an immediate sync cycle (ingest + optional Mode A/B bidirectional remote sync).
    pub async fn sync_now(
        self: &Arc<Self>,
        remote_name: Option<String>,
        auto_push: Option<bool>,
    ) -> IpcResult<DaemonSyncNowResponse> {
        if !self.paths.is_initialized() {
            return Err(IpcError::not_initialized(
                &self.paths.home.to_string_lossy(),
            ));
        }

        let validated_remote = match remote_name.as_deref().map(str::trim).filter(|s| !s.is_empty())
        {
            Some(r) => Some(crate::paths::validate_remote_name(r)?),
            None => None,
        };

        // Fast-path single-flight check BEFORE queuing onto `ControlMsg::SyncNow` so manual
        // clicks while a background upload is in progress return `alreadyInProgress: true` in 0ms!
        let (effective_remote, effective_push, is_running, last_sync) = {
            let st = self.state.read().await;
            let r = validated_remote
                .clone()
                .or_else(|| st.options.remote_name.clone())
                .or_else(|| {
                    read_json_object(&self.paths.config_path)
                        .ok()
                        .and_then(|c| {
                            c.get("defaultRemote")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(ToString::to_string)
                        })
                });
            (
                r,
                auto_push.unwrap_or(st.options.auto_push),
                st.running,
                st.last_sync.clone(),
            )
        };
        if effective_push {
            if let Some(ref rname) = effective_remote {
                if is_remote_sync_in_flight(&self.paths, rname) {
                    let report = self.status().await;
                    return Ok(DaemonSyncNowResponse {
                        mode: if is_running { "daemon" } else { "direct" }.to_string(),
                        triggered: false,
                        completed: false,
                        already_in_progress: Some(true),
                        pid: report.pid,
                        summary: last_sync,
                        state: report.state,
                    });
                }
            }
        }

        // Route through active service loop when running so ticks don't overlap
        let tx_opt = {
            let guard = self.handle.lock().await;
            guard
                .as_ref()
                .filter(|h| !h.task.is_finished())
                .map(|h| h.tx.clone())
        };

        if let Some(tx) = tx_opt {
            let (reply_tx, reply_rx) = oneshot::channel();
            if tx
                .send(ControlMsg::SyncNow {
                    remote_name: validated_remote.clone(),
                    auto_push,
                    reply: reply_tx,
                })
                .await
                .is_ok()
            {
                if let Ok(res) = reply_rx.await {
                    return res;
                }
            }
        }

        // Direct in-process sync when background service is stopped
        self.execute_sync_cycle_isolated(validated_remote, auto_push, "direct", true)
            .await
    }

    pub fn read_logs_sync(&self, tail_lines: usize) -> DaemonLogsResponse {
        read_sync_logs_sync(&self.paths, tail_lines)
    }

    async fn run_loop(
        self: Arc<Self>,
        mut rx: mpsc::Receiver<ControlMsg>,
        tx_self: mpsc::Sender<ControlMsg>,
        mut opts: SyncServiceOptions,
    ) {
        // Best-effort TCC-safe filesystem watcher across detected enabled harness directories
        let _watcher = self.build_tcc_safe_watcher(tx_self.clone()).await;

        // Optional real-time Mode B SSE listener when default remote is `"huma-server"` & autoSync is enabled
        let mut sse_listener: Option<SseListenerHandle> = None;
        let mut sse_pull_deadline: Option<Instant> = None;
        let mut sse_pending_remote: Option<String> = None;
        self.reconcile_sse_listener(&opts, &tx_self, &mut sse_listener)
            .await;

        let mut poll_interval = tokio::time::interval(opts.effective_interval());
        poll_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // Consume immediate zero tick so startup stays instantaneous
        poll_interval.tick().await;

        let mut debounce_check = tokio::time::interval(Duration::from_secs(5));
        debounce_check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut dirty_since: Option<Instant> = None;

        // One-shot startup catch-up sync timer when pending outbox backlog exists OR the bound
        // remote has never been pulled yet (empty sync_cursors -> fast cold pull).
        let mut startup_catchup_deadline: Option<Instant> = {
            let (paused, pending_events, pending_sessions) = {
                let st = self.state.read().await;
                (
                    st.paused,
                    st.pending_upload_commits,
                    st.pending_upload_sessions,
                )
            };
            if let Some(reason) =
                self.compute_catchup_reason(paused, &opts, pending_events, pending_sessions)
            {
                append_sync_log(
                    &self.paths.v2_sync_log_path,
                    &format!(
                        "[service] scheduling {}s startup catch-up sync ({reason})",
                        self.startup_catchup_delay.as_secs()
                    ),
                );
                Some(Instant::now() + self.startup_catchup_delay)
            } else {
                None
            }
        };

        loop {
            tokio::select! {
                Some(msg) = rx.recv() => {
                    match msg {
                        ControlMsg::ReloadConfig(new_opts) => {
                            let prev_auto_push = opts.auto_push;
                            let prev_remote = opts.remote_name.clone();
                            opts = new_opts;
                            poll_interval = tokio::time::interval(opts.effective_interval());
                            poll_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                            poll_interval.tick().await;
                            sse_pull_deadline = None;
                            sse_pending_remote = None;

                            let (paused, pending_events, pending_sessions) = {
                                let st = self.state.read().await;
                                (
                                    st.paused,
                                    st.pending_upload_commits,
                                    st.pending_upload_sessions,
                                )
                            };
                            if let Some(reason) = self.compute_catchup_reason(
                                paused,
                                &opts,
                                pending_events,
                                pending_sessions,
                            ) {
                                let config_activated = opts.auto_push != prev_auto_push
                                    || opts.remote_name != prev_remote;
                                if startup_catchup_deadline.is_none() || config_activated {
                                    append_sync_log(
                                        &self.paths.v2_sync_log_path,
                                        &format!(
                                            "[service] scheduling {}s reload catch-up sync ({reason})",
                                            self.startup_catchup_delay.as_secs()
                                        ),
                                    );
                                    startup_catchup_deadline =
                                        Some(Instant::now() + self.startup_catchup_delay);
                                }
                            } else {
                                startup_catchup_deadline = None;
                            }

                            self.reconcile_sse_listener(&opts, &tx_self, &mut sse_listener).await;
                            append_sync_log(
                                &self.paths.v2_sync_log_path,
                                &format!(
                                    "[service] reloaded config (profile={}, interval={}s, idle={}s, auto_push={}, remote={})",
                                    opts.resource_profile,
                                    opts.interval_seconds,
                                    opts.idle_seconds,
                                    opts.auto_push,
                                    opts.remote_name.as_deref().unwrap_or("local-only")
                                ),
                            );
                        }
                        ControlMsg::SetPaused(paused) => {
                            if paused {
                                sse_pull_deadline = None;
                                sse_pending_remote = None;
                                startup_catchup_deadline = None;
                            }
                            self.reconcile_sse_listener(&opts, &tx_self, &mut sse_listener).await;
                        }
                        ControlMsg::FsChanged => {
                            dirty_since = Some(Instant::now());
                            let mut st = self.state.write().await;
                            st.last_activity_at = Some(now_iso_string());
                        }
                        ControlMsg::SseRemoteEvent { remote_name, event } => {
                            let paused = self.state.read().await.paused;
                            if paused || !opts.auto_push {
                                continue;
                            }
                            if self.is_sse_event_already_applied(&remote_name, &event) {
                                continue;
                            }
                            sse_pending_remote = Some(remote_name);
                            sse_pull_deadline = Some(Instant::now() + SSE_PULL_DEBOUNCE);
                        }
                        ControlMsg::SyncNow { remote_name, auto_push, reply } => {
                            dirty_since = None;
                            sse_pull_deadline = None;
                            sse_pending_remote = None;
                            startup_catchup_deadline = None;
                            let res = self.execute_sync_cycle_isolated(remote_name, auto_push, "daemon", true).await;
                            let _ = reply.send(res);
                        }
                        ControlMsg::Stop(ack) => {
                            drop(sse_listener.take());
                            {
                                let mut st = self.state.write().await;
                                st.sse_active = false;
                            }
                            let _ = ack.send(());
                            break;
                        }
                    }
                }
                _ = async {
                    match startup_catchup_deadline {
                        Some(deadline) => tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)).await,
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    startup_catchup_deadline = None;
                    let paused = self.state.read().await.paused;
                    if !paused && opts.auto_push && opts.remote_name.is_some() {
                        dirty_since = None;
                        append_sync_log(
                            &self.paths.v2_sync_log_path,
                            "[service] triggering catch-up sync (pending outbox or cold remote pull)",
                        );
                        let _ = self.execute_sync_cycle_isolated(opts.remote_name.clone(), Some(opts.auto_push), "daemon", false).await;
                    }
                }
                _ = async {
                    match sse_pull_deadline {
                        Some(deadline) => tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)).await,
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    sse_pull_deadline = None;
                    let target_remote = sse_pending_remote.take().or_else(|| opts.remote_name.clone());
                    let paused = self.state.read().await.paused;
                    if !paused && opts.auto_push {
                        if let Some(rname) = target_remote {
                            self.execute_sse_pull_isolated(&rname).await;
                        }
                    }
                }
                _ = debounce_check.tick() => {
                    if let Some(dirty_at) = dirty_since {
                        let paused = self.state.read().await.paused;
                        if paused {
                            continue;
                        }
                        let fs_idle_secs = dirty_at.elapsed().as_secs();
                        let hid_idle_secs = query_system_hid_idle_seconds().unwrap_or(fs_idle_secs);
                        let effective_idle = fs_idle_secs.min(hid_idle_secs);
                        let threshold = opts.idle_seconds.max(3);
                        if effective_idle >= threshold {
                            dirty_since = None;
                            startup_catchup_deadline = None;
                            let _ = self.execute_sync_cycle_isolated(opts.remote_name.clone(), Some(opts.auto_push), "daemon", false).await;
                        }
                    }
                }
                _ = poll_interval.tick() => {
                    let paused = self.state.read().await.paused;
                    if paused {
                        continue;
                    }
                    dirty_since = None;
                    startup_catchup_deadline = None;
                    let _ = self.execute_sync_cycle_isolated(opts.remote_name.clone(), Some(opts.auto_push), "daemon", false).await;
                }
            }
        }
    }

    fn is_sse_event_already_applied(&self, remote_name: &str, event: &ModeBSseEvent) -> bool {
        let Ok((db, _, _)) = self.engine.open_store() else {
            return false;
        };
        let project_seq = db
            .get_sync_cursor(remote_name, "server_project", event.project_id.as_str())
            .ok()
            .flatten()
            .and_then(|c| c.cursor_value.parse::<u64>().ok())
            .unwrap_or(0);
        project_seq >= event.server_seq
    }

    async fn reconcile_sse_listener(
        &self,
        opts: &SyncServiceOptions,
        tx_ctrl: &mpsc::Sender<ControlMsg>,
        current: &mut Option<SseListenerHandle>,
    ) {
        let paused = self.state.read().await.paused;
        let desired = if paused || !opts.auto_push {
            None
        } else {
            match crate::remotes::build_mode_b_sse_catalog(&self.paths, opts.remote_name.as_deref())
            {
                Ok(target) => target,
                Err(err) => {
                    append_sync_log(
                        &self.paths.v2_sync_log_path,
                        &format!("[sse] unable to initialize Mode B SSE listener: {}", err.message),
                    );
                    None
                }
            }
        };

        // Keep existing SSE subscription alive if fingerprint matches and task is still running
        if let (Some((want_fp, _)), Some(active)) = (&desired, current.as_ref()) {
            if &active.fingerprint == want_fp && !active.task.is_finished() {
                return;
            }
        }

        let mut changed = false;
        if let Some(old) = current.take() {
            append_sync_log(
                &self.paths.v2_sync_log_path,
                &format!(
                    "[sse] stopped Mode B SSE listener for remote={}",
                    old.fingerprint.remote_name
                ),
            );
            drop(old);
            changed = true;
        }

        if let Some((fp, catalog)) = desired {
            let (cancel_tx, cancel_rx) = watch::channel(false);
            let paths = self.paths.clone();
            let engine = Arc::clone(&self.engine);
            let remote_name = fp.remote_name.clone();
            let tx_clone = tx_ctrl.clone();
            append_sync_log(
                &self.paths.v2_sync_log_path,
                &format!(
                    "[sse] starting Mode B SSE listener for remote={} ({})",
                    fp.remote_name, fp.server_url
                ),
            );
            let task = tokio::spawn(async move {
                run_mode_b_sse_loop(paths, engine, remote_name, catalog, tx_clone, cancel_rx).await;
            });
            *current = Some(SseListenerHandle {
                fingerprint: fp,
                cancel_tx,
                task,
            });
            let mut st = self.state.write().await;
            if !st.sse_active {
                st.sse_active = true;
                changed = true;
            }
        } else {
            let mut st = self.state.write().await;
            if st.sse_active {
                st.sse_active = false;
                changed = true;
            }
        }

        if changed {
            let report = self.status().await;
            self.notify_state_changed(report);
        }
    }

    async fn execute_sse_pull_isolated(self: &Arc<Self>, remote_name: &str) {
        let svc = Arc::clone(self);
        let rname = remote_name.to_string();
        let handle = tokio::spawn(async move {
            svc.execute_sse_pull(&rname).await;
        });
        let mut abort_guard = AbortHandleOnDrop(Some(handle.abort_handle()));
        let join_res = handle.await;
        abort_guard.0 = None;
        if let Err(join_err) = join_res {
            let detail = if join_err.is_panic() {
                format_panic_payload(join_err.into_panic().as_ref())
            } else {
                join_err.to_string()
            };
            let msg = format!("[sse] remote={remote_name} pull task panicked: {detail}");
            eprintln!("{msg}");
            append_sync_log(&self.paths.v2_sync_log_path, &msg);
            self.record_cycle_panic(
                &format!("SSE pull panicked: {detail}"),
                "sse",
                false,
                Some(remote_name),
            )
            .await;
        }
    }

    async fn execute_sse_pull(self: &Arc<Self>, remote_name: &str) {
        let mut phase_guard = self.phase_reset_guard(Some(remote_name.to_string()));
        let gen = self.progress_gen.fetch_add(1, AtomicOrdering::SeqCst) + 1;
        {
            let mut st = self.state.write().await;
            st.phase = "pulling".to_string();
            st.active_remote = Some(remote_name.to_string());
            st.pull_progress = None;
            st.upload_progress = None;
            st.in_flight_pull = InFlightPullMetrics::default();
            st.last_error = None;
        }
        self.notify_state_changed(self.status().await);

        let pull_cb = self.make_pull_progress_callback(remote_name.to_string(), gen);
        let now = now_iso_string();
        let (pulled, events_pulled, turns_indexed, heads_advanced, sync_error) =
            match crate::remotes::pull_remote_with_progress(
                &self.paths,
                &self.engine,
                Some(remote_name),
                Some(pull_cb),
            )
            .await
            {
                Ok((resolved, rep)) => {
                    append_sync_log(
                        &self.paths.v2_sync_log_path,
                        &format!(
                            "[sse] remote={resolved} pulled {} events ({} turns, {} snapshots)",
                            rep.events_pulled, rep.turns_indexed, rep.snapshots_indexed
                        ),
                    );
                    (
                        rep.events_pulled > 0,
                        rep.events_pulled,
                        rep.turns_indexed,
                        rep.heads_advanced,
                        None,
                    )
                }
                Err(err) => {
                    append_sync_log(
                        &self.paths.v2_sync_log_path,
                        &format!("[sse] remote={remote_name} pull error: {}", err.message),
                    );
                    (false, 0, 0, 0, Some(err.message))
                }
            };
        self.progress_gen.fetch_add(1, AtomicOrdering::SeqCst);

        let (tracked_count, pending_count, pending_sessions) =
            self.query_pending_counts(Some(remote_name));
        let remote_counts = self.try_query_remote_counts();

        let (report, final_pulled_event, sse_pulled_sessions) = {
            let mut st = self.state.write().await;
            let pulled_sessions = st
                .in_flight_pull
                .pulled_sessions
                .max(if events_pulled > 0 { heads_advanced } else { 0 });
            let pulled_turns = turns_indexed.max(st.in_flight_pull.pulled_turns);
            let completed_waves = st
                .in_flight_pull
                .completed_waves
                .max(usize::from(pulled_sessions > 0));
            let total_waves = st.in_flight_pull.total_waves.max(completed_waves);
            let final_ev = if pulled_sessions > st.in_flight_pull.emitted_pulled_sessions {
                Some(SyncPulledEvent {
                    remote_name: remote_name.to_string(),
                    pulled_sessions,
                    pulled_turns,
                    completed_waves,
                    total_waves,
                })
            } else {
                None
            };

            let summary_json = json!({
                "at": now,
                "timestamp": now,
                "ok": sync_error.is_none(),
                "trigger": "sse",
                "ingestedCreated": 0,
                "ingestedUpdated": 0,
                "turnsAdded": 0,
                "artifactsWritten": 0,
                "committed": false,
                "commitSha": Value::Null,
                "remoteName": remote_name,
                "pulled": pulled || pulled_sessions > 0,
                "pushed": false,
                "eventsPulled": events_pulled,
                "pulledSessions": pulled_sessions,
                "pulledTurns": pulled_turns,
                "turnsIndexed": turns_indexed,
                "diverged": false,
                "error": sync_error,
            });

            st.total_syncs += 1;
            st.last_tick_at = Some(now.clone());
            if sync_error.is_none() || pulled_sessions > 0 || pulled_turns > 0 {
                st.last_pull_at = Some(now);
                st.last_pull_sessions = Some(pulled_sessions);
                st.last_pull_turns = Some(pulled_turns);
            }
            st.tracked_sessions_count = tracked_count;
            st.pending_upload_commits = pending_count;
            st.pending_upload_sessions = pending_sessions;
            st.pending_upload = pending_count > 0;
            if let Some((remote_sessions, remote_devices)) = remote_counts {
                st.remote_sessions_count = Some(remote_sessions);
                st.remote_devices_count = Some(remote_devices);
            }
            st.last_sync = Some(summary_json);
            st.last_error = sync_error.clone();
            st.in_flight_pull = InFlightPullMetrics::default();
            if st.active_remote.as_deref() == Some(remote_name) {
                st.active_remote = None;
                st.pull_progress = None;
                st.upload_progress = None;
            }
            if st.active_remote.is_none() {
                st.phase = resting_phase(&st, sync_error.is_some());
            }
            (st.to_status_report(&self.paths), final_ev, pulled_sessions)
        };
        phase_guard.disarm();

        self.notify_state_changed(report);
        if let Some(ev) = final_pulled_event {
            self.notify_sync_pulled(ev);
        }
        if (pulled || sse_pulled_sessions > 0) && self.engine.has_auto_mirror_enabled_harnesses() {
            self.run_auto_mirror_isolated().await;
        }
    }

    async fn build_tcc_safe_watcher(
        &self,
        tx: mpsc::Sender<ControlMsg>,
    ) -> Option<RecommendedWatcher> {
        let detections = self.engine.detect_harnesses().await;
        let user_home = user_home_dir();
        let watch_dirs: Vec<PathBuf> = detections
            .harnesses
            .into_iter()
            .filter(|h| h.detected && h.enabled)
            .filter_map(|h| h.data_dir.map(PathBuf::from))
            .filter(|p| p.is_dir())
            // CRITICAL TCC GUARD: never watch ~/Desktop, ~/Documents, ~/Downloads, ~/Library/Mobile Documents or symlinks to them!
            .filter(|p| !is_protected_or_symlink_to_protected(p, &user_home))
            .collect();

        if watch_dirs.is_empty() {
            return None;
        }

        let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            if let Ok(event) = res {
                if !matches!(event.kind, notify::EventKind::Access(_)) {
                    let _ = tx.try_send(ControlMsg::FsChanged);
                }
            }
        })
        .ok()?;

        let mut watched_count = 0usize;
        for dir in watch_dirs {
            if watcher.watch(&dir, RecursiveMode::Recursive).is_ok() {
                watched_count += 1;
            }
        }

        if watched_count > 0 {
            append_sync_log(
                &self.paths.v2_sync_log_path,
                &format!("[watcher] watching {watched_count} TCC-safe harness directories"),
            );
            Some(watcher)
        } else {
            None
        }
    }

    async fn record_cycle_panic(
        &self,
        err_msg: &str,
        trigger: &str,
        manual_trigger: bool,
        remote_name: Option<&str>,
    ) {
        self.progress_gen.fetch_add(1, AtomicOrdering::SeqCst);
        let now = now_iso_string();
        let summary_json = json!({
            "at": now,
            "timestamp": now,
            "ok": false,
            "trigger": if manual_trigger { "manual" } else { trigger },
            "ingestedCreated": 0,
            "ingestedUpdated": 0,
            "turnsAdded": 0,
            "artifactsWritten": 0,
            "committed": false,
            "commitSha": Value::Null,
            "remoteName": remote_name,
            "pushed": false,
            "pulled": false,
            "diverged": false,
            "error": err_msg,
        });
        let report = {
            let mut st = self.state.write().await;
            st.last_tick_at = Some(now);
            st.last_sync = Some(summary_json);
            st.last_error = Some(err_msg.to_string());
            st.active_remote = None;
            st.upload_progress = None;
            st.pull_progress = None;
            st.in_flight_pull = InFlightPullMetrics::default();
            st.phase = "error".to_string();
            st.to_status_report(&self.paths)
        };
        self.notify_state_changed(report);
    }

    /// Runs `execute_sync_cycle` inside a dedicated `tokio::spawn` task so any unexpected panic
    /// is isolated, logged to `sync.log`, reflected in `last_error` + reset out of
    /// `"snapshotting"`/`"uploading"`, and NEVER kills `SyncService::run_loop`.
    async fn execute_sync_cycle_isolated(
        self: &Arc<Self>,
        remote_override: Option<String>,
        auto_push_override: Option<bool>,
        mode: &str,
        manual_trigger: bool,
    ) -> IpcResult<DaemonSyncNowResponse> {
        let svc = Arc::clone(self);
        let mode_owned = mode.to_string();
        let remote_for_log = remote_override.clone();
        let handle = tokio::spawn(async move {
            svc.execute_sync_cycle(
                remote_override,
                auto_push_override,
                &mode_owned,
                manual_trigger,
            )
            .await
        });
        let mut abort_guard = AbortHandleOnDrop(Some(handle.abort_handle()));
        let join_res = handle.await;
        abort_guard.0 = None;

        match join_res {
            Ok(res) => res,
            Err(join_err) => {
                let err_msg = if join_err.is_panic() {
                    let panic_msg = format_panic_payload(join_err.into_panic().as_ref());
                    let log_line = format!("[sync] cycle panicked ({mode}): {panic_msg}");
                    eprintln!("{log_line}");
                    append_sync_log(&self.paths.v2_sync_log_path, &log_line);
                    format!("Sync cycle panicked: {panic_msg}")
                } else {
                    let log_line = format!("[sync] cycle cancelled ({mode}): {join_err}");
                    eprintln!("{log_line}");
                    append_sync_log(&self.paths.v2_sync_log_path, &log_line);
                    format!("Sync cycle cancelled: {join_err}")
                };
                self.record_cycle_panic(
                    &err_msg,
                    if manual_trigger { "manual" } else { "auto" },
                    manual_trigger,
                    remote_for_log.as_deref(),
                )
                .await;
                Err(IpcError::internal(err_msg))
            }
        }
    }

    async fn execute_sync_cycle(
        self: &Arc<Self>,
        remote_override: Option<String>,
        auto_push_override: Option<bool>,
        mode: &str,
        manual_trigger: bool,
    ) -> IpcResult<DaemonSyncNowResponse> {
        let nonce = if manual_trigger {
            Some(Uuid::new_v4().to_string())
        } else {
            None
        };

        let (resolved_remote, should_push) = {
            let st = self.state.read().await;
            let r = remote_override
                .or_else(|| st.options.remote_name.clone())
                .or_else(|| {
                    read_json_object(&self.paths.config_path)
                        .ok()
                        .and_then(|c| {
                            c.get("defaultRemote")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(ToString::to_string)
                        })
                });
            let push = auto_push_override.unwrap_or(st.options.auto_push);
            (r, push)
        };

        // Acquire per-remote single-flight guard BEFORE touching state so overlapping
        // background/manual syncs never spawn competing transfers or clobber active progress.
        let _remote_guard: Option<RemoteSyncGuard> = if should_push {
            if let Some(ref rname) = resolved_remote {
                match RemoteSyncGuard::try_acquire(remote_sync_lock_key(&self.paths, rname)) {
                    Some(guard) => Some(guard),
                    None => {
                        append_sync_log(
                            &self.paths.v2_sync_log_path,
                            &format!(
                                "[sync] remote={rname} already in progress; skipping overlapping {mode} sync"
                            ),
                        );
                        let report = self.status().await;
                        let last_sync = self.state.read().await.last_sync.clone();
                        return Ok(DaemonSyncNowResponse {
                            mode: mode.to_string(),
                            triggered: false,
                            completed: false,
                            already_in_progress: Some(true),
                            pid: report.pid,
                            summary: last_sync,
                            state: report.state,
                        });
                    }
                }
            } else {
                None
            }
        } else {
            None
        };

        let mut phase_guard =
            self.phase_reset_guard(if should_push { resolved_remote.clone() } else { None });

        {
            let mut st = self.state.write().await;
            st.phase = "snapshotting".to_string();
            st.last_error = None;
            st.total_ticks += 1;
            st.last_tick_at = Some(now_iso_string());
            if let Some(ref n) = nonce {
                st.last_sync_now_nonce = Some(n.clone());
            }
            if should_push {
                st.active_remote = resolved_remote.clone();
            }
        }
        self.notify_state_changed(self.status().await);

        #[cfg(test)]
        if let Some(hook) = self
            .cycle_fault_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .cloned()
        {
            hook();
        }

        // 1. In-process live session ingestion (error- and panic-isolated so local ingest failures
        //    NEVER block cloud pull/push of already-queued events or other machines' sessions!).
        let (batch, ingest_error): (IngestBatchSummary, Option<(String, IpcError)>) =
            match std::panic::AssertUnwindSafe(self.engine.ingest_sessions(IngestSessionsParams {
                all: true,
                include_native_mirror: manual_trigger,
                snapshot_kind: Some(if manual_trigger {
                    SnapshotKind::HeadLatest
                } else {
                    SnapshotKind::Auto
                }),
                force: false,
                ..Default::default()
            }))
            .catch_unwind()
            .await
            {
                Ok(Ok(b)) => (b, None),
                Ok(Err(err)) => {
                    let err_msg = format_ipc_error_readable(&err);
                    let log_line =
                        format!("[sync] ingest warning (continuing remote sync): {err_msg}");
                    eprintln!("{log_line}");
                    append_sync_log(&self.paths.v2_sync_log_path, &log_line);
                    (IngestBatchSummary::default(), Some((err_msg, err)))
                }
                Err(panic_payload) => {
                    let panic_msg = format_panic_payload(panic_payload.as_ref());
                    let log_line =
                        format!("[sync] ingest panicked (continuing remote sync): {panic_msg}");
                    eprintln!("{log_line}");
                    append_sync_log(&self.paths.v2_sync_log_path, &log_line);
                    let formatted = format!("Ingest panicked: {panic_msg}");
                    (
                        IngestBatchSummary::default(),
                        Some((formatted.clone(), IpcError::internal(formatted))),
                    )
                }
            };

        let committed = batch.created > 0 || batch.updated > 0 || batch.total_turns_added > 0;

        // Refresh pending counts immediately after ingest (before push) so UI sees live backlog
        let (tracked_before_push, pending_before_push, pending_sessions_before_push) =
            self.query_pending_counts(resolved_remote.as_deref());
        {
            let mut st = self.state.write().await;
            st.tracked_sessions_count = tracked_before_push;
            st.pending_upload_commits = pending_before_push;
            st.pending_upload_sessions = pending_sessions_before_push;
            st.pending_upload = pending_before_push > 0;
        }

        // 2. Optional remote Mode A / Mode B bidirectional sync with live PullProgress + PushProgress streaming
        let mut pushed = false;
        let mut events_pushed = 0usize;
        let mut pulled = false;
        let mut events_pulled = 0usize;
        let mut turns_indexed = 0usize;
        let mut heads_advanced = 0usize;
        let mut sync_error: Option<String> = None;
        let mut sync_ipc_error: Option<IpcError> = None;
        let mut did_remote_sync = false;

        if should_push {
            if let Some(ref rname) = resolved_remote {
                did_remote_sync = true;
                let gen = self.progress_gen.fetch_add(1, AtomicOrdering::SeqCst) + 1;
                {
                    let mut st = self.state.write().await;
                    st.phase = "pulling".to_string();
                    st.active_remote = Some(rname.clone());
                    st.pull_progress = None;
                    st.upload_progress = None;
                    st.in_flight_pull = InFlightPullMetrics::default();
                }
                self.notify_state_changed(self.status().await);

                let pull_progress_cb = self.make_pull_progress_callback(rname.clone(), gen);
                let push_progress_cb = self.make_upload_progress_callback(rname.clone(), gen);

                let sync_res = crate::remotes::sync_remote_bidirectional_with_held_guard(
                    &self.paths,
                    &self.engine,
                    Some(rname.as_str()),
                    Some(pull_progress_cb),
                    Some(push_progress_cb),
                )
                .await;

                self.progress_gen.fetch_add(1, AtomicOrdering::SeqCst);

                match sync_res {
                    Ok((_resolved, rep)) => {
                        events_pulled = rep.pull.events_pulled;
                        turns_indexed = rep.pull.turns_indexed;
                        heads_advanced = rep.pull.heads_advanced;
                        pulled = rep.pull.events_pulled > 0;
                        events_pushed = rep.push.events_pushed;
                        pushed = rep.push.events_pushed > 0 || rep.push.wire_bytes_uploaded > 0;
                        if pushed {
                            crate::remotes::invalidate_quota_cache(&self.paths, rname);
                        }
                        append_sync_log(
                            &self.paths.v2_sync_log_path,
                            &format!(
                                "[sync] remote={rname} pulled={} events (turns={}, heads={}) pushed={} events (packs={}, chunks={})",
                                rep.pull.events_pulled,
                                rep.pull.turns_indexed,
                                rep.pull.heads_advanced,
                                rep.push.events_pushed,
                                rep.push.packs_uploaded,
                                rep.push.chunks_uploaded
                            ),
                        );
                    }
                    Err(err) => {
                        let readable = format_ipc_error_readable(&err);
                        sync_error = Some(readable.clone());
                        sync_ipc_error = Some(err);
                        append_sync_log(
                            &self.paths.v2_sync_log_path,
                            &format!("[sync] remote={rname} error: {readable}"),
                        );
                    }
                }
            }
        }

        // If no remote sync was attempted (local-only mode) and ingest failed, surface that error.
        if !did_remote_sync {
            if let Some((err_msg, ipc_err)) = ingest_error {
                sync_error = Some(err_msg);
                sync_ipc_error = Some(ipc_err);
            }
        }

        let now = now_iso_string();
        let (tracked_count, pending_count, pending_sessions) =
            self.query_pending_counts(resolved_remote.as_deref());
        let remote_counts = self.try_query_remote_counts();
        let partial_upload_committed =
            sync_error.is_some() && pending_count < pending_before_push;
        if partial_upload_committed {
            if let Some(ref rname) = resolved_remote {
                crate::remotes::invalidate_quota_cache(&self.paths, rname);
            }
        }

        let (report, summary_json, final_pulled_event, cycle_pulled_any) = {
            let mut st = self.state.write().await;
            let pulled_sessions = st
                .in_flight_pull
                .pulled_sessions
                .max(if events_pulled > 0 { heads_advanced } else { 0 });
            let pulled_turns = turns_indexed.max(st.in_flight_pull.pulled_turns);
            let completed_waves = st
                .in_flight_pull
                .completed_waves
                .max(usize::from(pulled_sessions > 0));
            let total_waves = st.in_flight_pull.total_waves.max(completed_waves);
            let final_ev = if did_remote_sync
                && pulled_sessions > st.in_flight_pull.emitted_pulled_sessions
            {
                resolved_remote.as_ref().map(|rname| SyncPulledEvent {
                    remote_name: rname.clone(),
                    pulled_sessions,
                    pulled_turns,
                    completed_waves,
                    total_waves,
                })
            } else {
                None
            };
            let did_pull_any = pulled || pulled_sessions > 0;

            let summary_json = json!({
                "at": now,
                "timestamp": now,
                "ok": sync_error.is_none(),
                "trigger": if manual_trigger { "manual" } else { "auto" },
                "ingestedCreated": batch.created,
                "ingestedUpdated": batch.updated,
                "turnsAdded": batch.total_turns_added,
                "artifactsWritten": batch.total_artifacts_written,
                "committed": committed,
                "commitSha": batch.latest_snapshot_hash,
                "remoteName": resolved_remote,
                "pushed": pushed,
                "pulled": did_pull_any,
                "eventsPulled": events_pulled,
                "pulledSessions": pulled_sessions,
                "pulledTurns": pulled_turns,
                "turnsIndexed": turns_indexed,
                "diverged": false,
                "error": sync_error,
            });

            if committed {
                st.total_commits += 1;
            }
            st.total_syncs += 1;
            if did_remote_sync && (sync_error.is_none() || pulled_sessions > 0 || pulled_turns > 0)
            {
                st.last_pull_at = Some(now.clone());
                st.last_pull_sessions = Some(pulled_sessions);
                st.last_pull_turns = Some(pulled_turns);
            }
            if pushed || partial_upload_committed {
                st.last_upload_at = Some(now.clone());
            }
            st.tracked_sessions_count = tracked_count;
            st.pending_upload_commits = pending_count;
            st.pending_upload_sessions = pending_sessions;
            st.pending_upload = pending_count > 0;
            if let Some((remote_sessions, remote_devices)) = remote_counts {
                st.remote_sessions_count = Some(remote_sessions);
                st.remote_devices_count = Some(remote_devices);
            }
            st.last_sync = Some(summary_json.clone());
            st.last_error = sync_error.clone();
            st.in_flight_pull = InFlightPullMetrics::default();
            if resolved_remote.is_none() || st.active_remote == resolved_remote {
                st.pull_progress = None;
                st.upload_progress = None;
                st.active_remote = None;
            }
            if st.active_remote.is_none() {
                st.phase = resting_phase(&st, sync_error.is_some());
            }
            (
                st.to_status_report(&self.paths),
                summary_json,
                final_ev,
                did_pull_any,
            )
        };
        phase_guard.disarm();

        append_sync_log(
            &self.paths.v2_sync_log_path,
            &format!(
                "[sync] cycle complete ({mode}): created={}, updated={}, failed={}, turns={}, remote={}, pending_events={}, pending_sessions={}",
                batch.created,
                batch.updated,
                batch.failed,
                batch.total_turns_added,
                resolved_remote.as_deref().unwrap_or("none"),
                pending_count,
                pending_sessions
            ),
        );
        self.notify_state_changed(report.clone());
        if let Some(ev) = final_pulled_event {
            self.notify_sync_pulled(ev);
        }

        drop(_remote_guard);

        let should_auto_mirror = (cycle_pulled_any
            && self.engine.has_auto_mirror_enabled_harnesses())
            || (committed && self.engine.has_cross_agent_auto_mirror_enabled());
        if should_auto_mirror {
            self.run_auto_mirror_isolated().await;
        }

        if sync_error.is_none() && events_pushed > 0 {
            if let Some(ref rname) = resolved_remote {
                self.maybe_spawn_auto_maintenance(rname).await;
            }
        }

        if manual_trigger {
            if let Some(err) = sync_ipc_error {
                return Err(err);
            }
        }

        Ok(DaemonSyncNowResponse {
            mode: mode.to_string(),
            triggered: true,
            completed: sync_error.is_none(),
            already_in_progress: Some(false),
            pid: report.pid,
            summary: Some(summary_json),
            state: report.state,
        })
    }
}

async fn run_mode_b_sse_loop(
    paths: HumaPaths,
    engine: Arc<V2Engine>,
    remote_name: String,
    catalog: ModeBServerCatalog,
    tx_ctrl: mpsc::Sender<ControlMsg>,
    mut cancel_rx: watch::Receiver<bool>,
) {
    let mut backoff = SSE_RECONNECT_INITIAL_BACKOFF;
    let mut last_seq = engine
        .open_store()
        .ok()
        .and_then(|(db, _, _)| {
            db.get_sync_cursor(&remote_name, "server_project", "*")
                .ok()
                .flatten()
        })
        .and_then(|c| c.cursor_value.parse::<u64>().ok());

    loop {
        if *cancel_rx.borrow() {
            return;
        }

        let connect_res = tokio::select! {
            changed = cancel_rx.changed() => {
                if changed.is_err() || *cancel_rx.borrow() {
                    return;
                }
                continue;
            }
            res = catalog.subscribe_sse(None, last_seq) => res,
        };

        match connect_res {
            Ok(mut sub) => {
                backoff = SSE_RECONNECT_INITIAL_BACKOFF;
                append_sync_log(
                    &paths.v2_sync_log_path,
                    &format!(
                        "[sse] connected to Mode B stream remote={remote_name} (after_seq={})",
                        last_seq.map_or_else(|| "none".to_string(), |s| s.to_string())
                    ),
                );

                loop {
                    tokio::select! {
                        changed = cancel_rx.changed() => {
                            if changed.is_err() || *cancel_rx.borrow() {
                                sub.cancel();
                                return;
                            }
                        }
                        maybe_item = sub.next_event() => {
                            match maybe_item {
                                Some(Ok(ev)) => {
                                    last_seq = Some(last_seq.map_or(ev.server_seq, |prev| prev.max(ev.server_seq)));
                                    if tx_ctrl
                                        .send(ControlMsg::SseRemoteEvent {
                                            remote_name: remote_name.clone(),
                                            event: ev,
                                        })
                                        .await
                                        .is_err()
                                    {
                                        sub.cancel();
                                        return;
                                    }
                                }
                                Some(Err(err)) => {
                                    append_sync_log(
                                        &paths.v2_sync_log_path,
                                        &format!(
                                            "[sse] stream error on remote={remote_name}: {err}; reconnecting in {}ms",
                                            backoff.as_millis()
                                        ),
                                    );
                                    sub.cancel();
                                    break;
                                }
                                None => {
                                    append_sync_log(
                                        &paths.v2_sync_log_path,
                                        &format!(
                                            "[sse] stream closed on remote={remote_name}; reconnecting in {}ms",
                                            backoff.as_millis()
                                        ),
                                    );
                                    break;
                                }
                            }
                        }
                    }
                }
            }
            Err(err) => {
                append_sync_log(
                    &paths.v2_sync_log_path,
                    &format!(
                        "[sse] subscribe failed on remote={remote_name}: {err}; retrying in {}ms",
                        backoff.as_millis()
                    ),
                );
            }
        }

        let sleep_dur = backoff;
        backoff = (backoff * 2).min(SSE_RECONNECT_MAX_BACKOFF);
        tokio::select! {
            changed = cancel_rx.changed() => {
                if changed.is_err() || *cancel_rx.borrow() {
                    return;
                }
            }
            _ = tokio::time::sleep(sleep_dur) => {}
        }
    }
}

/// Reads the tail lines of `~/.huma/v2/sync.log` (stripping any ANSI sequences).
pub fn read_sync_logs_sync(paths: &HumaPaths, tail_lines: usize) -> DaemonLogsResponse {
    let log_path = paths.v2_sync_log_path.to_string_lossy().into_owned();
    let max_lines = tail_lines.clamp(1, 5000);
    let Ok(content) = fs::read_to_string(&paths.v2_sync_log_path) else {
        return DaemonLogsResponse {
            log_path,
            lines: Vec::new(),
        };
    };

    let all: Vec<String> = content.lines().map(strip_ansi_escapes).collect();
    let start = all.len().saturating_sub(max_lines);
    DaemonLogsResponse {
        log_path,
        lines: all[start..].to_vec(),
    }
}

/// Appends a timestamped structured line to `~/.huma/v2/sync.log` with bounded rolling truncation.
pub fn append_sync_log(log_path: &Path, line: &str) {
    if let Some(parent) = log_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(meta) = fs::metadata(log_path) {
        if meta.len() > MAX_SYNC_LOG_BYTES {
            let rotated = log_path.with_extension("log.1");
            let _ = fs::rename(log_path, rotated);
        }
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(log_path) {
        let ts = now_iso_string();
        let _ = writeln!(file, "{ts} {}", strip_ansi_escapes(line));
    }
}

/// Queries macOS HID idle duration in seconds via `ioreg -c IOHIDSystem`.
/// Returns `None` on non-macOS or if unavailable (caller falls back to fs-activity idle time).
pub fn query_system_hid_idle_seconds() -> Option<u64> {
    #[cfg(target_os = "macos")]
    {
        let out = std::process::Command::new("/usr/sbin/ioreg")
            .args(["-c", "IOHIDSystem"])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let stdout = String::from_utf8_lossy(&out.stdout);
        parse_macos_hid_idle_seconds(&stdout)
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// Parses `HIDIdleTime` (nanoseconds) from `ioreg -c IOHIDSystem` output into whole seconds.
pub fn parse_macos_hid_idle_seconds(ioreg_output: &str) -> Option<u64> {
    for line in ioreg_output.lines() {
        if let Some(idx) = line.find("\"HIDIdleTime\"") {
            let rest = &line[idx + "\"HIDIdleTime\"".len()..];
            if let Some(eq_idx) = rest.find('=') {
                let num_str = rest[eq_idx + 1..].trim();
                let digits: String = num_str.chars().take_while(|c| c.is_ascii_digit()).collect();
                if let Ok(ns) = digits.parse::<u64>() {
                    return Some(ns / 1_000_000_000);
                }
            }
        }
    }
    None
}

/// Parses `tasklist /FI "PID eq <pid>" /FO CSV /NH` output and matches the exact 2nd CSV column (PID).
pub fn parse_windows_tasklist_csv_contains_pid(stdout: &str, pid: u32) -> bool {
    for raw_line in stdout.lines() {
        let line = raw_line.trim();
        if !line.starts_with('"') {
            continue;
        }
        let mut fields: Vec<String> = Vec::new();
        let mut current = String::new();
        let mut in_quotes = false;
        let mut chars = line.chars().peekable();
        while let Some(ch) = chars.next() {
            match ch {
                '"' => {
                    if in_quotes && chars.peek() == Some(&'"') {
                        current.push('"');
                        let _ = chars.next();
                    } else {
                        in_quotes = !in_quotes;
                    }
                }
                ',' if !in_quotes => {
                    fields.push(std::mem::take(&mut current));
                }
                _ => current.push(ch),
            }
        }
        fields.push(current);

        if let Some(pid_col) = fields.get(1) {
            if pid_col.trim().parse::<u32>().ok() == Some(pid) {
                return true;
            }
        }
    }
    false
}

/// Cleanly stops any legacy external v1 daemon PID (`~/.huma/daemon.pid`) found during
/// v1->v2 migration, startup, or uninstall. Never spawns external `huma` CLI.
pub fn stop_legacy_v1_daemon_if_present(paths: &HumaPaths) -> bool {
    let Ok(raw) = fs::read_to_string(&paths.daemon_pid_path) else {
        return false;
    };
    let Some(pid) = raw.trim().parse::<u32>().ok().filter(|&p| p > 0) else {
        let _ = fs::remove_file(&paths.daemon_pid_path);
        return false;
    };

    // Never signal ourselves
    if pid == std::process::id() {
        let _ = fs::remove_file(&paths.daemon_pid_path);
        return false;
    }

    #[cfg(unix)]
    let stopped_any = {
        // SAFETY: `kill(pid, 0)` only checks process liveness; `SIGTERM` stops legacy v1 daemon.
        let alive = unsafe { libc::kill(pid as libc::pid_t, 0) == 0 };
        if alive {
            unsafe {
                libc::kill(pid as libc::pid_t, libc::SIGTERM);
            }
            true
        } else {
            false
        }
    };
    #[cfg(windows)]
    let stopped_any = {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        true
    };
    #[cfg(not(any(unix, windows)))]
    let stopped_any = false;

    let _ = fs::remove_file(&paths.daemon_pid_path);
    stopped_any
}

/// Checks legacy macOS LaunchAgent status (`~/Library/LaunchAgents/dev.huma.daemon.plist`)
/// for Settings/Uninstall visibility.
pub fn check_macos_daemon_launch_agent() -> (bool, bool, Option<bool>) {
    #[cfg(target_os = "macos")]
    {
        let plist_path = crate::paths::user_home_dir()
            .join("Library")
            .join("LaunchAgents")
            .join("dev.huma.daemon.plist");
        let installed = plist_path.is_file();
        if !installed {
            return (true, false, Some(false));
        }
        // SAFETY: `getuid()` is always safe.
        let uid = unsafe { libc::getuid() };
        let target = format!("gui/{uid}/dev.huma.daemon");
        let loaded = std::process::Command::new("/bin/launchctl")
            .args(["print", &target])
            .output()
            .ok()
            .map(|o| o.status.success());
        (true, true, loaded)
    }
    #[cfg(not(target_os = "macos"))]
    {
        (false, false, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remotes::{get_remote_quota_with_options, upsert_remote, UpsertRemoteParams};
    use huma_adapters::AdapterEnv;
    use huma_core::dlp::DefaultDlpScanner;
    use huma_core::fingerprint::ProjectIdentity;
    use huma_core::ids::{HarnessId, ProjectId};
    use huma_core::ingest::{ingest_exported_session, IngestRequest, IngestTurn};
    use huma_core::model::{ProjectKind, TurnRole, TurnStatus, TurnType};
    use huma_core::traits::DlpPolicy;
    use std::collections::BTreeMap;
    use tempfile::TempDir;

    #[tokio::test]
    async fn upload_progress_callback_refreshes_pending_counts_and_invalidates_quota_per_wave() {
        let tmp = TempDir::new().expect("tempdir");
        let home = tmp.path().join("home");
        let remote_dir = tmp.path().join("remote-origin");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&remote_dir).unwrap();

        let paths = HumaPaths::from_home(home.join(".huma"));
        let engine = Arc::new(V2Engine::with_adapter_env(
            paths.clone(),
            AdapterEnv::with_home(&home),
        ));
        engine
            .init_huma(None, Some("dev-live-wave"), Some("Live Wave Mac"))
            .await
            .expect("init_huma");

        upsert_remote(
            &paths,
            UpsertRemoteParams {
                name: "origin".to_string(),
                mode: "add".to_string(),
                provider: "local-folder".to_string(),
                url: remote_dir.to_string_lossy().into_owned(),
                set_as_default: Some(true),
                ..Default::default()
            },
        )
        .await
        .expect("upsert local-folder remote");

        // Warm quota-cache.json so we can verify per-wave invalidation
        let initial_quota = get_remote_quota_with_options(&paths, Some("origin".to_string()), false)
            .await
            .expect("warm quota cache");
        assert_eq!(initial_quota.from_cache, Some(false));
        assert!(
            read_json_object(&paths.v2_quota_cache_path)
                .unwrap()
                .contains_key("origin"),
            "origin entry must exist in quota-cache.json before upload"
        );

        // Ingest 3 distinct sessions into SQLite -> creates pending outbox events across 3 sessions
        let (db, cas, clock) = engine.open_store().expect("open_store");
        let dlp = DefaultDlpScanner::new();
        let policy = DlpPolicy::enterprise_default();
        let proj = ProjectIdentity {
            project_id: ProjectId::new("git-cafebabe12345678").unwrap(),
            name: "live-wave-proj".to_string(),
            kind: ProjectKind::Git,
            root_path: None,
            git_root_commit: Some("cafebabe12345678cafebabe12345678cafebabe".to_string()),
            git_remote_url: Some("github.com/huma-test/live-wave-proj".to_string()),
            raw_git_remote_url: None,
            code_commit_sha: None,
            code_branch: None,
        };

        let mut session_ids = Vec::new();
        for idx in 1..=3usize {
            let outcome = ingest_exported_session(
                &IngestRequest {
                    device_id: "dev-live-wave".to_string(),
                    harness: HarnessId::ClaudeCode,
                    conversation_id: Some(format!("conv-live-wave-{idx}")),
                    title: format!("Live Wave Session #{idx}"),
                    project_identity_override: Some(proj.clone()),
                    created_at: format!("2026-12-04T07:0{idx}:00Z"),
                    updated_at: format!("2026-12-04T07:0{idx}:10Z"),
                    turns: vec![IngestTurn {
                        step_index: Some(0),
                        role: TurnRole::User,
                        turn_type: TurnType::Message,
                        content: format!("Live wave turn content #{idx}"),
                        thinking: None,
                        tool_calls: Vec::new(),
                        model: None,
                        status: TurnStatus::Completed,
                        usage: None,
                        code_provenance: None,
                        created_at: format!("2026-12-04T07:0{idx}:05Z"),
                        metadata: None,
                    }],
                    artifacts: Vec::new(),
                    snapshot_kind: SnapshotKind::HeadLatest,
                    ..Default::default()
                },
                &db,
                cas.as_ref(),
                &clock,
                &dlp,
                &policy,
            )
            .expect("ingest session");
            session_ids.push(outcome.session_id.to_string());
        }

        let all_pending = db
            .list_pending_outbox_events("origin", false, 1000)
            .expect("list pending outbox");
        let total_events = all_pending.len() as u64;
        assert!(total_events >= 6, "expected >= 6 pending outbox events");

        let mut by_session: BTreeMap<String, Vec<Uuid>> = BTreeMap::new();
        let mut non_session_ids: Vec<Uuid> = Vec::new();
        for ev in &all_pending {
            if let Some(ref sid) = ev.session_id {
                by_session
                    .entry(sid.to_string())
                    .or_default()
                    .push(ev.event_id);
            } else {
                non_session_ids.push(ev.event_id);
            }
        }
        let mut wave1_ids = non_session_ids;
        wave1_ids.extend(by_session.remove(&session_ids[0]).unwrap_or_default());
        let wave2_ids = by_session.remove(&session_ids[1]).unwrap_or_default();
        let wave3_ids = by_session.remove(&session_ids[2]).unwrap_or_default();
        assert!(!wave1_ids.is_empty() && !wave2_ids.is_empty() && !wave3_ids.is_empty());

        let svc = Arc::new(SyncService::new(paths.clone(), Arc::clone(&engine)));
        let emitted: Arc<Mutex<Vec<DaemonStatusReport>>> = Arc::new(Mutex::new(Vec::new()));
        let emitted_cb = Arc::clone(&emitted);
        svc.set_state_change_callback(Arc::new(move |rep| {
            emitted_cb.lock().unwrap().push(rep);
        }));

        let gen = svc.set_manual_remote_uploading("origin").await;
        let cb = svc.make_upload_progress_callback("origin".to_string(), gen);

        // Initial state seeded before wave 1: 3 tracked sessions, 3 pending sessions, no lastUploadAt
        let init_state = svc.status().await.state.expect("init state");
        assert_eq!(init_state["trackedSessionsCount"].as_u64(), Some(3));
        assert_eq!(init_state["pendingUploadSessions"].as_u64(), Some(3));
        assert_eq!(init_state["pendingUploadCommits"].as_u64(), Some(total_events));
        assert_eq!(init_state["pendingUpload"], Value::Bool(true));
        assert!(init_state["lastUploadAt"].is_null());

        // Wave 1 uploading: pending counts still 3, quota cache still intact
        cb(PushProgress {
            remote_name: "origin".to_string(),
            stage: "uploading".to_string(),
            completed_objects: 0,
            total_objects: 6,
            completed_bytes: 0,
            total_bytes: 6000,
            completed_events: 0,
            total_events: total_events as usize,
            wave_index: 1,
            total_waves: 3,
            detail: Some("Uploading wave 1/3".to_string()),
        });
        assert!(
            read_json_object(&paths.v2_quota_cache_path)
                .unwrap()
                .contains_key("origin"),
            "wave 1 uploading must not prematurely invalidate quota cache"
        );

        // Simulate wave 1 committing its outbox events in SQLite, then emitting committing progress
        db.mark_outbox_events_uploaded(&wave1_ids, "origin", &now_iso_string())
            .expect("mark wave 1 uploaded");
        cb(PushProgress {
            remote_name: "origin".to_string(),
            stage: "committing".to_string(),
            completed_objects: 2,
            total_objects: 6,
            completed_bytes: 2000,
            total_bytes: 6000,
            completed_events: wave1_ids.len(),
            total_events: total_events as usize,
            wave_index: 1,
            total_waves: 3,
            detail: Some("Committed wave 1/3".to_string()),
        });

        let expected_after_w1 = (wave2_ids.len() + wave3_ids.len()) as u64;
        let after_w1_event = emitted
            .lock()
            .unwrap()
            .last()
            .cloned()
            .expect("wave 1 state-changed event")
            .state
            .expect("wave 1 state");
        assert_eq!(after_w1_event["trackedSessionsCount"].as_u64(), Some(3));
        assert_eq!(
            after_w1_event["pendingUploadSessions"].as_u64(),
            Some(2),
            "pendingUploadSessions must drop from 3 -> 2 immediately when wave 1 commits"
        );
        assert_eq!(
            after_w1_event["pendingUploadCommits"].as_u64(),
            Some(expected_after_w1),
            "pendingUploadCommits must reflect wave 1 commit immediately"
        );
        assert_eq!(after_w1_event["pendingUpload"], Value::Bool(true));
        let w1_upload_at = after_w1_event["lastUploadAt"]
            .as_str()
            .expect("lastUploadAt must be populated once pending commits strictly decrease")
            .to_string();

        // Re-warm quota cache, then advance wave_index past wave 1 (wave 2 uploading) -> must invalidate quota cache!
        let _ = get_remote_quota_with_options(&paths, Some("origin".to_string()), true)
            .await
            .expect("re-warm quota cache before wave 2");
        assert!(read_json_object(&paths.v2_quota_cache_path)
            .unwrap()
            .contains_key("origin"));

        cb(PushProgress {
            remote_name: "origin".to_string(),
            stage: "uploading".to_string(),
            completed_objects: 2,
            total_objects: 6,
            completed_bytes: 2000,
            total_bytes: 6000,
            completed_events: wave1_ids.len(),
            total_events: total_events as usize,
            wave_index: 2,
            total_waves: 3,
            detail: Some("Uploading wave 2/3".to_string()),
        });
        assert!(
            !read_json_object(&paths.v2_quota_cache_path)
                .unwrap()
                .contains_key("origin"),
            "advancing wave_index past wave 1 must invalidate quota-cache.json for origin"
        );

        // Commit wave 2 in SQLite and emit committing progress -> pending sessions drop 2 -> 1
        tokio::time::sleep(Duration::from_millis(5)).await;
        db.mark_outbox_events_uploaded(&wave2_ids, "origin", &now_iso_string())
            .expect("mark wave 2 uploaded");
        cb(PushProgress {
            remote_name: "origin".to_string(),
            stage: "committing".to_string(),
            completed_objects: 4,
            total_objects: 6,
            completed_bytes: 4000,
            total_bytes: 6000,
            completed_events: wave1_ids.len() + wave2_ids.len(),
            total_events: total_events as usize,
            wave_index: 2,
            total_waves: 3,
            detail: Some("Committed wave 2/3".to_string()),
        });
        let after_w2_state = svc.status().await.state.expect("wave 2 state");
        assert_eq!(after_w2_state["pendingUploadSessions"].as_u64(), Some(1));
        assert_eq!(
            after_w2_state["pendingUploadCommits"].as_u64(),
            Some(wave3_ids.len() as u64)
        );
        assert_ne!(
            after_w2_state["lastUploadAt"].as_str(),
            Some(w1_upload_at.as_str()),
            "lastUploadAt must advance when wave 2 strictly decreases pending commits"
        );

        // Re-warm quota cache, commit final wave 3, emit finished progress -> pending=0 & quota cache invalidated!
        let _ = get_remote_quota_with_options(&paths, Some("origin".to_string()), true)
            .await
            .expect("re-warm quota cache before wave 3 finish");
        db.mark_outbox_events_uploaded(&wave3_ids, "origin", &now_iso_string())
            .expect("mark wave 3 uploaded");
        cb(PushProgress {
            remote_name: "origin".to_string(),
            stage: "committing".to_string(),
            completed_objects: 6,
            total_objects: 6,
            completed_bytes: 6000,
            total_bytes: 6000,
            completed_events: total_events as usize,
            total_events: total_events as usize,
            wave_index: 3,
            total_waves: 3,
            detail: Some("Committed wave 3/3".to_string()),
        });
        let after_w3_state = svc.status().await.state.expect("wave 3 state");
        assert_eq!(after_w3_state["trackedSessionsCount"].as_u64(), Some(3));
        assert_eq!(after_w3_state["pendingUploadSessions"].as_u64(), Some(0));
        assert_eq!(after_w3_state["pendingUploadCommits"].as_u64(), Some(0));
        assert_eq!(after_w3_state["pendingUpload"], Value::Bool(false));
        assert!(
            !read_json_object(&paths.v2_quota_cache_path)
                .unwrap()
                .contains_key("origin"),
            "finishing final wave must invalidate quota-cache.json for origin"
        );
    }
}
