use crate::config::{
    apply_harness_overrides, clamp_auto_mirror_mode, load_config, load_desktop_prefs,
    persist_onboarding_completed, persist_onboarding_reset, requires_native_binary_mirror,
    resolve_effective_locale, set_harness_auto_mirror as set_harness_auto_mirror_sync,
    set_harness_auto_mirror_mode as set_harness_auto_mirror_mode_sync,
    set_harness_enabled as set_harness_enabled_sync, set_language as set_language_sync,
    supports_cross_agent_mirror, update_config as update_config_sync,
};
use crate::engine::{
    setup_antigravity_skill_sync, AutoMirrorProgressCallback, IngestSessionsParams, V2Engine,
    DEFAULT_AUTO_MIRROR_PER_CYCLE,
};
use crate::error::{IpcError, IpcResult};
use crate::paths::{check_tool_availability as check_tools_sync, expand_tilde};
use crate::permissions;
use crate::remotes::{self, UpsertRemoteParams};
use crate::sessions;
use crate::sync_service::check_macos_daemon_launch_agent;
use crate::tray::{
    emit_navigate_main, hide_popover_window, refresh_tray_menu, show_main_window,
};
use crate::types::{
    ActivityHeatmapReport, AppBootstrap, AutoMirrorMode, AutoMirrorProgressEvent,
    AutoMirrorRunReport, AutostartStatusResponse, ClearAutoMirrorReport,
    ClearRemoteCredentialsResponse, CompactRemoteResult, CompleteOnboardingResponse, ConfigPatch,
    ConfiguredRemote, DaemonControlResponse, DaemonLogsResponse, DaemonStatusReport,
    DaemonStopResponse, DaemonSyncNowResponse, DeleteBranchResponse, DesktopUpdateState,
    DetectHarnessesResponse, DlpAuditEventItem, ExportGitLayoutResult, GcRemoteResult,
    GitCommitDetailResponse, GitLogResponse, GitOperationStatusEvent, GitRefsResponse,
    HydrateHeadResult, InitHumaResponse, ListRemotesResponse, ListSessionsResponse,
    LocalCoalesceResult, MountCloudflareOauthResponse, MountGoogleDriveOauthInput,
    MountGoogleDriveOauthResponse, NavigateEvent, OkResponse, OpenPermissionSettingsResponse,
    PermissionPane, PermissionsStatusReport, PickDirectoryResponse, RemoteQuotaPolicy,
    RemoteQuotaReport, RemoteRotateResult, RemoveRemoteResponse, ResetOnboardingResponse,
    SearchSessionsResult, SessionDetailResponse, SetAutostartResponse, SetDefaultRemoteResponse,
    SetLanguageResponse, SetPopoverPinnedResult, SetupAntigravityResponse, StatusResponse,
    SynthesizeHeadsResult, TailscaleConnectRequest, TailscaleSettingsPatch, TailscaleStatusReport,
    TailscaleSyncPeersResult, ToolAvailabilityResponse, UninstallExecuteResponse, UninstallOptions,
    UninstallPreviewResponse, UpdateLaunchResponse, V1MigrationReport, V1MigrationStatus,
    VerifyRemoteResponse,
};
use crate::uninstall;
use crate::AppState;
use futures_util::FutureExt;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, State};
use tauri_plugin_autostart::ManagerExt as AutostartManagerExt;
use tauri_plugin_dialog::DialogExt;
use url::Url;

fn emit_git_op(app: &AppHandle, op: &str, running: bool, message: Option<String>) {
    let _ = app.emit(
        "git:operation-status",
        GitOperationStatusEvent {
            op: op.to_string(),
            running,
            message,
        },
    );
}

/// RAII guard guaranteeing `git:operation-status(op, false, None)` is always emitted and
/// any paired [`SyncPhaseResetGuard`] clears `"snapshotting"` / `"uploading"` state even if
/// an awaited command future panics, returns early, or is cancelled.
struct ManualSyncOpGuard {
    app: AppHandle,
    op: &'static str,
    phase_guard: Option<crate::sync_service::SyncPhaseResetGuard>,
    active: bool,
}

impl ManualSyncOpGuard {
    fn start(
        app: AppHandle,
        op: &'static str,
        phase_guard: Option<crate::sync_service::SyncPhaseResetGuard>,
    ) -> Self {
        emit_git_op(&app, op, true, None);
        Self {
            app,
            op,
            phase_guard,
            active: true,
        }
    }

    fn disarm_phase_guard(&mut self) {
        if let Some(pg) = self.phase_guard.as_mut() {
            pg.disarm();
        }
    }

    fn finish(mut self) {
        if self.active {
            self.active = false;
            emit_git_op(&self.app, self.op, false, None);
            refresh_tray_menu(&self.app);
        }
    }
}

impl Drop for ManualSyncOpGuard {
    fn drop(&mut self) {
        // Drop phase_guard first so SyncService state is reset before refreshing UI/tray.
        let _ = self.phase_guard.take();
        if self.active {
            self.active = false;
            emit_git_op(&self.app, self.op, false, None);
            refresh_tray_menu(&self.app);
        }
    }
}

fn emit_quota_invalidated(app: &AppHandle, remote_name: Option<&str>) {
    let _ = app.emit(
        "quota:invalidated",
        json!({
            "remoteName": remote_name,
        }),
    );
}

fn current_platform_name() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "macos"
    }
    #[cfg(target_os = "windows")]
    {
        "windows"
    }
    #[cfg(target_os = "linux")]
    {
        "linux"
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        std::env::consts::OS
    }
}

fn current_arch_name() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "x64",
        other => other,
    }
}

// ---------------------------------------------------------------------------
// 3.1 App, Overview & Config
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn get_app_bootstrap(state: State<'_, AppState>) -> IpcResult<AppBootstrap> {
    let paths = state.paths.clone();
    tokio::task::spawn_blocking(move || {
        let initialized = paths.is_initialized();
        let (locale, saved_language) = resolve_effective_locale(&paths);
        let prefs = load_desktop_prefs(&paths);
        let v1_repo_exists = paths.v1_repo_exists();
        let v2_migrated = paths.v2_migrated();
        let migration_prompt_needed = paths.migration_prompt_needed();

        Ok(AppBootstrap {
            initialized,
            huma_home: paths.home.to_string_lossy().into_owned(),
            repo_dir: paths.v2_home.to_string_lossy().into_owned(),
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            cli_version: None,
            platform: current_platform_name().to_string(),
            arch: current_arch_name().to_string(),
            locale,
            saved_language,
            close_to_tray: prefs.close_to_tray,
            onboarding_completed: prefs.onboarding_completed,
            v2_engine: true,
            v1_repo_exists,
            v2_migrated,
            migration_prompt_needed,
        })
    })
    .await
    .map_err(|e| IpcError::internal(format!("Bootstrap task failed: {e}")))?
}

#[tauri::command]
pub async fn init_huma(
    state: State<'_, AppState>,
    default_branch: Option<String>,
    device_id: Option<String>,
    device_name: Option<String>,
) -> IpcResult<InitHumaResponse> {
    state
        .engine
        .init_huma(
            default_branch.as_deref(),
            device_id.as_deref(),
            device_name.as_deref(),
        )
        .await
}

#[tauri::command]
pub async fn get_status(
    state: State<'_, AppState>,
    include_live: Option<bool>,
) -> IpcResult<StatusResponse> {
    state
        .engine
        .get_status(include_live.unwrap_or(false))
        .await
}

#[tauri::command]
pub async fn get_config(state: State<'_, AppState>) -> IpcResult<Value> {
    let paths = state.paths.clone();
    tokio::task::spawn_blocking(move || load_config(&paths))
        .await
        .map_err(|e| IpcError::internal(format!("Config read task failed: {e}")))?
}

#[tauri::command]
pub async fn update_config(
    state: State<'_, AppState>,
    patch: ConfigPatch,
) -> IpcResult<Value> {
    if let Some(close_to_tray) = patch.close_to_tray {
        state.close_to_tray.store(close_to_tray, Ordering::SeqCst);
    }
    let affects_sync = patch.resource_profile.is_some()
        || patch.idle_seconds.is_some()
        || patch.interval_seconds.is_some()
        || patch.auto_sync.is_some()
        || patch.default_remote.is_some();

    let paths = state.paths.clone();
    let result = tokio::task::spawn_blocking(move || update_config_sync(&paths, &patch))
        .await
        .map_err(|e| IpcError::internal(format!("Config update task failed: {e}")))??;

    if affects_sync {
        state.sync_service.reload_config_from_disk().await;
    }

    Ok(result)
}

#[tauri::command]
pub async fn set_language(
    app: AppHandle,
    state: State<'_, AppState>,
    locale: String,
) -> IpcResult<SetLanguageResponse> {
    let paths = state.paths.clone();
    let res = tokio::task::spawn_blocking(move || set_language_sync(&paths, &locale))
        .await
        .map_err(|e| IpcError::internal(format!("Set language task failed: {e}")))??;
    refresh_tray_menu(&app);
    Ok(res)
}

#[tauri::command]
pub async fn detect_harnesses(state: State<'_, AppState>) -> IpcResult<DetectHarnessesResponse> {
    Ok(state.engine.detect_harnesses().await)
}

#[tauri::command]
pub async fn set_harness_enabled(
    app: AppHandle,
    state: State<'_, AppState>,
    harness: String,
    enabled: bool,
) -> IpcResult<Value> {
    let paths = state.paths.clone();
    let updated =
        tokio::task::spawn_blocking(move || set_harness_enabled_sync(&paths, &harness, enabled))
            .await
            .map_err(|e| IpcError::internal(format!("Harness toggle task failed: {e}")))??;
    let _ = app.emit("harnesses:changed", ());
    Ok(updated)
}

fn make_auto_mirror_progress_callback(
    app: AppHandle,
    emitted_by_harness: Arc<Mutex<HashMap<String, usize>>>,
) -> AutoMirrorProgressCallback {
    Arc::new(move |ev: AutoMirrorProgressEvent| {
        let _ = app.emit("auto-mirror:progress", &ev);
        let should_emit_refresh = {
            if let Ok(mut map) = emitted_by_harness.lock() {
                let prev = map.get(&ev.harness).copied().unwrap_or(0);
                let cadence_ok = !ev.active
                    || requires_native_binary_mirror(&ev.harness)
                    || ev.mirrored == 1
                    || ev.mirrored % 5 == 0
                    || ev.completed >= ev.total;
                if ev.mirrored > prev && cadence_ok {
                    map.insert(ev.harness.clone(), ev.mirrored);
                    true
                } else {
                    false
                }
            } else {
                false
            }
        };
        if should_emit_refresh {
            let _ = app.emit("harnesses:changed", ());
            let _ = app.emit("sessions:updated", ());
        }
        if !ev.active {
            let _ = app.emit("auto-mirror:updated", ());
            if !should_emit_refresh {
                let _ = app.emit("harnesses:changed", ());
            }
        }
    })
}

fn spawn_background_auto_mirror_for_harness(
    app: AppHandle,
    engine: Arc<V2Engine>,
    log_path: PathBuf,
    harness: String,
) {
    if harness == "antigravity" {
        engine.notify_antigravity_watch_needed();
    }
    tauri::async_runtime::spawn(async move {
        let emitted_by_harness: Arc<Mutex<HashMap<String, usize>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let progress_cb =
            make_auto_mirror_progress_callback(app.clone(), Arc::clone(&emitted_by_harness));

        match std::panic::AssertUnwindSafe(engine.run_auto_mirror_pass_with_progress(
            Some(&harness),
            DEFAULT_AUTO_MIRROR_PER_CYCLE,
            Some(progress_cb),
        ))
        .catch_unwind()
        .await
        {
            Ok(Ok(rep)) => {
                if rep.mirrored_count > 0 || rep.failed_count > 0 {
                    crate::sync_service::append_sync_log(
                        &log_path,
                        &format!(
                            "[auto-mirror] mirrored={} skipped={} failed={}",
                            rep.mirrored_count, rep.skipped_count, rep.failed_count
                        ),
                    );
                }
                let emitted_total: usize = emitted_by_harness
                    .lock()
                    .ok()
                    .map(|m| m.values().sum())
                    .unwrap_or(0);
                if rep.mirrored_count > 0 && emitted_total < rep.mirrored_count {
                    let _ = app.emit("harnesses:changed", ());
                    let _ = app.emit("sessions:updated", ());
                }
                if rep.mirrored_count > 0 || rep.pending_antigravity_restart {
                    let _ = app.emit("auto-mirror:updated", ());
                    let _ = app.emit("harnesses:changed", ());
                }
            }
            Ok(Err(err)) => {
                crate::sync_service::append_sync_log(
                    &log_path,
                    &format!(
                        "[auto-mirror] background pass failed for harness={harness}: {}",
                        crate::sync_service::format_ipc_error_readable(&err)
                    ),
                );
            }
            Err(panic_payload) => {
                let panic_msg =
                    crate::sync_service::format_panic_payload(panic_payload.as_ref());
                crate::sync_service::append_sync_log(
                    &log_path,
                    &format!(
                        "[auto-mirror] background pass panicked for harness={harness}: {panic_msg}"
                    ),
                );
            }
        }
    });
}

#[tauri::command]
pub async fn set_harness_auto_mirror_mode(
    app: AppHandle,
    state: State<'_, AppState>,
    harness: String,
    mode: String,
) -> IpcResult<Value> {
    let parsed_mode = AutoMirrorMode::parse_str(&mode).ok_or_else(|| {
        IpcError::invalid_input(format!(
            "Unsupported autoMirrorMode \"{mode}\". Expected \"off\", \"same-harness\", or \"cross-agent\"."
        ))
    })?;
    let paths = state.paths.clone();
    let harness_for_persist = harness.clone();
    let updated = tokio::task::spawn_blocking(move || {
        set_harness_auto_mirror_mode_sync(&paths, &harness_for_persist, parsed_mode)
    })
    .await
    .map_err(|e| IpcError::internal(format!("Harness auto-mirror mode task failed: {e}")))??;

    let _ = app.emit("harnesses:changed", ());
    let _ = app.emit("auto-mirror:updated", ());

    if clamp_auto_mirror_mode(&harness, parsed_mode).is_enabled() {
        spawn_background_auto_mirror_for_harness(
            app,
            state.engine.clone(),
            state.paths.v2_sync_log_path.clone(),
            harness,
        );
    }

    Ok(updated)
}

#[tauri::command]
pub async fn set_harness_auto_mirror(
    app: AppHandle,
    state: State<'_, AppState>,
    harness: String,
    auto_mirror: bool,
) -> IpcResult<Value> {
    let paths = state.paths.clone();
    let harness_for_persist = harness.clone();
    let updated = tokio::task::spawn_blocking(move || {
        set_harness_auto_mirror_sync(&paths, &harness_for_persist, auto_mirror)
    })
    .await
    .map_err(|e| IpcError::internal(format!("Harness auto-mirror toggle task failed: {e}")))??;

    let _ = app.emit("harnesses:changed", ());
    let _ = app.emit("auto-mirror:updated", ());

    let requested_mode = if auto_mirror {
        if supports_cross_agent_mirror(&harness) {
            AutoMirrorMode::CrossAgent
        } else {
            AutoMirrorMode::SameHarness
        }
    } else {
        AutoMirrorMode::Off
    };
    if clamp_auto_mirror_mode(&harness, requested_mode).is_enabled() {
        spawn_background_auto_mirror_for_harness(
            app,
            state.engine.clone(),
            state.paths.v2_sync_log_path.clone(),
            harness,
        );
    }

    Ok(updated)
}

#[tauri::command]
pub async fn run_auto_mirror_now(
    app: AppHandle,
    state: State<'_, AppState>,
    harness: Option<String>,
) -> IpcResult<AutoMirrorRunReport> {
    let target = harness
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let emitted_by_harness: Arc<Mutex<HashMap<String, usize>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let progress_cb =
        make_auto_mirror_progress_callback(app.clone(), Arc::clone(&emitted_by_harness));

    let report = state
        .engine
        .run_auto_mirror_pass_with_progress(target, DEFAULT_AUTO_MIRROR_PER_CYCLE, Some(progress_cb))
        .await?;
    if report.mirrored_count > 0 || report.failed_count > 0 {
        crate::sync_service::append_sync_log(
            &state.paths.v2_sync_log_path,
            &format!(
                "[auto-mirror] mirrored={} skipped={} failed={}",
                report.mirrored_count, report.skipped_count, report.failed_count
            ),
        );
    }
    let emitted_total: usize = emitted_by_harness
        .lock()
        .ok()
        .map(|m| m.values().sum())
        .unwrap_or(0);
    if report.mirrored_count > 0 && emitted_total < report.mirrored_count {
        let _ = app.emit("harnesses:changed", ());
        let _ = app.emit("sessions:updated", ());
    }
    if report.mirrored_count > 0 || report.pending_antigravity_restart {
        let _ = app.emit("auto-mirror:updated", ());
        let _ = app.emit("harnesses:changed", ());
    }
    Ok(report)
}

#[tauri::command]
pub async fn clear_harness_auto_mirrors(
    app: AppHandle,
    state: State<'_, AppState>,
    harness: String,
) -> IpcResult<ClearAutoMirrorReport> {
    let report = state.engine.clear_harness_auto_mirrors(&harness).await?;
    if report.removed_count > 0 {
        let _ = app.emit("auto-mirror:updated", ());
        let _ = app.emit("harnesses:changed", ());
        let _ = app.emit("sessions:updated", ());
    }
    Ok(report)
}

#[tauri::command]
pub async fn setup_antigravity_skill(
    uninstall: Option<bool>,
) -> IpcResult<SetupAntigravityResponse> {
    let do_uninstall = uninstall.unwrap_or(false);
    tokio::task::spawn_blocking(move || setup_antigravity_skill_sync(do_uninstall))
        .await
        .map_err(|e| IpcError::internal(format!("Setup skill task failed: {e}")))?
}

// ---------------------------------------------------------------------------
// 3.2 In-Process Tokio Sync Service (Daemon IPC Compatibility) & Autostart
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn get_daemon_status(state: State<'_, AppState>) -> IpcResult<DaemonStatusReport> {
    Ok(state.sync_service.status().await)
}

#[tauri::command]
pub async fn daemon_start(
    app: AppHandle,
    state: State<'_, AppState>,
    interval_seconds: Option<f64>,
    idle_seconds: Option<f64>,
    remote_name: Option<String>,
    auto_push: Option<bool>,
) -> IpcResult<DaemonStatusReport> {
    let report = state
        .sync_service
        .start(interval_seconds, idle_seconds, remote_name, auto_push)
        .await?;
    let _ = app.emit("daemon:state-changed", &report);
    refresh_tray_menu(&app);
    Ok(report)
}

#[tauri::command]
pub async fn daemon_stop(
    app: AppHandle,
    state: State<'_, AppState>,
) -> IpcResult<DaemonStopResponse> {
    let res = state.sync_service.stop(true).await?;
    let report = state.sync_service.status().await;
    let _ = app.emit("daemon:state-changed", &report);
    refresh_tray_menu(&app);
    Ok(res)
}

#[tauri::command]
pub async fn daemon_pause(
    app: AppHandle,
    state: State<'_, AppState>,
) -> IpcResult<DaemonControlResponse> {
    let res = state.sync_service.pause().await?;
    let report = state.sync_service.status().await;
    let _ = app.emit("daemon:state-changed", &report);
    refresh_tray_menu(&app);
    Ok(res)
}

#[tauri::command]
pub async fn daemon_resume(
    app: AppHandle,
    state: State<'_, AppState>,
) -> IpcResult<DaemonControlResponse> {
    let res = state.sync_service.resume().await?;
    let report = state.sync_service.status().await;
    let _ = app.emit("daemon:state-changed", &report);
    refresh_tray_menu(&app);
    Ok(res)
}

#[tauri::command]
pub async fn daemon_sync_now(
    app: AppHandle,
    state: State<'_, AppState>,
    remote_name: Option<String>,
    auto_push: Option<bool>,
) -> IpcResult<DaemonSyncNowResponse> {
    let op_guard = ManualSyncOpGuard::start(app.clone(), "sync", None);
    let res = match std::panic::AssertUnwindSafe(state.sync_service.sync_now(remote_name, auto_push))
        .catch_unwind()
        .await
    {
        Ok(res) => res,
        Err(panic_payload) => {
            let panic_msg = crate::sync_service::format_panic_payload(panic_payload.as_ref());
            let msg = format!("[sync] daemon_sync_now panicked: {panic_msg}");
            eprintln!("{msg}");
            crate::sync_service::append_sync_log(&state.paths.v2_sync_log_path, &msg);
            Err(IpcError::internal(format!(
                "Daemon sync_now panicked: {panic_msg}"
            )))
        }
    };
    let report = state.sync_service.status().await;
    let _ = app.emit("daemon:state-changed", &report);
    op_guard.finish();
    res
}

#[tauri::command]
pub async fn get_daemon_logs(
    state: State<'_, AppState>,
    tail_lines: Option<usize>,
) -> IpcResult<DaemonLogsResponse> {
    let svc = state.sync_service.clone();
    let lines = tail_lines.unwrap_or(200);
    tokio::task::spawn_blocking(move || Ok(svc.read_logs_sync(lines)))
        .await
        .map_err(|e| IpcError::internal(format!("Daemon logs task failed: {e}")))?
}

#[tauri::command]
pub async fn get_autostart_status(app: AppHandle) -> IpcResult<AutostartStatusResponse> {
    let app_enabled = app.autolaunch().is_enabled().unwrap_or(false);
    let (supported, installed, loaded) =
        tokio::task::spawn_blocking(check_macos_daemon_launch_agent)
            .await
            .unwrap_or((false, false, None));

    Ok(AutostartStatusResponse {
        app_autostart_enabled: app_enabled,
        daemon_launch_agent_supported: supported,
        daemon_launch_agent_installed: installed,
        daemon_launch_agent_loaded: loaded,
    })
}

#[tauri::command]
pub async fn set_app_autostart(
    app: AppHandle,
    enabled: bool,
) -> IpcResult<SetAutostartResponse> {
    let manager = app.autolaunch();
    let res = if enabled {
        manager.enable()
    } else {
        manager.disable()
    };
    res.map_err(|e| {
        IpcError::with_detail("AUTOSTART_ERROR", "Failed to update login autostart", e.to_string())
    })?;
    let actual = manager.is_enabled().unwrap_or(enabled);
    Ok(SetAutostartResponse { enabled: actual })
}

// ---------------------------------------------------------------------------
// 3.3 Sessions, Multi-Head Operations & Checkout
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn list_sessions(
    state: State<'_, AppState>,
    project_fingerprint: Option<String>,
    harness: Option<String>,
    include_live: Option<bool>,
    include_subagents: Option<bool>,
) -> IpcResult<ListSessionsResponse> {
    sessions::list_sessions(
        &state.engine,
        project_fingerprint,
        harness,
        include_live,
        include_subagents,
    )
    .await
}

#[tauri::command]
pub async fn get_session_detail(
    state: State<'_, AppState>,
    project_fingerprint: String,
    session_slug: String,
    session_id: Option<String>,
    head_id: Option<String>,
    ref_name: Option<String>,
) -> IpcResult<SessionDetailResponse> {
    let engine = state.engine.clone();
    tokio::task::spawn_blocking(move || {
        sessions::get_session_detail(
            &engine,
            &project_fingerprint,
            &session_slug,
            session_id.as_deref(),
            head_id.as_deref(),
            ref_name.as_deref(),
        )
    })
    .await
    .map_err(|e| IpcError::internal(format!("get_session_detail task failed: {e}")))?
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn snapshot_now(
    app: AppHandle,
    state: State<'_, AppState>,
    message: Option<String>,
    all: Option<bool>,
    project_fingerprint: Option<String>,
    session_slug: Option<String>,
    harness: Option<String>,
    include_full_transcript: Option<bool>,
    include_large_artifacts: Option<bool>,
) -> IpcResult<Value> {
    emit_git_op(&app, "snapshot", true, None);
    let res = sessions::snapshot_now(
        &state.engine,
        message,
        all,
        project_fingerprint,
        session_slug,
        harness,
        include_full_transcript,
        include_large_artifacts,
    )
    .await;
    emit_git_op(&app, "snapshot", false, None);
    res
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn checkout_session(
    app: AppHandle,
    state: State<'_, AppState>,
    target: String,
    project_fingerprint: Option<String>,
    session_slug: Option<String>,
    session_id: Option<String>,
    head_id: Option<String>,
    target_conversation_id: Option<String>,
    to: Option<String>,
    mode: Option<String>,
    force: Option<bool>,
    dry_run: Option<bool>,
    out_dir: Option<String>,
) -> IpcResult<Value> {
    emit_git_op(&app, "checkout", true, None);
    let res = sessions::checkout_session(
        &state.engine,
        target,
        project_fingerprint,
        session_slug,
        session_id,
        head_id,
        target_conversation_id,
        to,
        mode,
        force,
        dry_run,
        out_dir,
    )
    .await;
    emit_git_op(&app, "checkout", false, None);
    res
}

// ---------------------------------------------------------------------------
// 3.4 Pure-Rust v2 Timeline, Checkpoints & Sync (zero `git` binary!)
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn git_list_refs(state: State<'_, AppState>) -> IpcResult<GitRefsResponse> {
    let engine = state.engine.clone();
    tokio::task::spawn_blocking(move || engine.list_refs())
        .await
        .map_err(|e| IpcError::internal(format!("git_list_refs task failed: {e}")))?
}

#[tauri::command]
pub async fn git_log(
    state: State<'_, AppState>,
    limit: Option<usize>,
    skip: Option<usize>,
    _all: Option<bool>,
    ref_name: Option<String>,
    project_fingerprint: Option<String>,
    search: Option<String>,
) -> IpcResult<GitLogResponse> {
    let engine = state.engine.clone();
    let lim = limit.unwrap_or(50);
    let sk = skip.unwrap_or(0);
    tokio::task::spawn_blocking(move || {
        engine.list_log(
            lim,
            sk,
            ref_name.as_deref(),
            project_fingerprint.as_deref(),
            search.as_deref(),
        )
    })
    .await
    .map_err(|e| IpcError::internal(format!("git_log task failed: {e}")))?
}

#[tauri::command]
pub async fn git_commit_detail(
    state: State<'_, AppState>,
    sha: String,
    include_semantic_diff: Option<bool>,
) -> IpcResult<GitCommitDetailResponse> {
    let engine = state.engine.clone();
    let inc = include_semantic_diff.unwrap_or(true);
    tokio::task::spawn_blocking(move || engine.commit_detail(&sha, inc))
        .await
        .map_err(|e| IpcError::internal(format!("git_commit_detail task failed: {e}")))?
}

#[tauri::command]
pub async fn git_diff(
    state: State<'_, AppState>,
    ref_a: Option<String>,
    ref_b: Option<String>,
    project_fingerprint: Option<String>,
    _path_filter: Option<String>,
) -> IpcResult<Value> {
    let engine = state.engine.clone();
    tokio::task::spawn_blocking(move || {
        engine.diff(
            ref_a.as_deref(),
            ref_b.as_deref(),
            project_fingerprint.as_deref(),
        )
    })
    .await
    .map_err(|e| IpcError::internal(format!("git_diff task failed: {e}")))?
}

#[tauri::command]
pub async fn git_switch_branch(state: State<'_, AppState>, name: String) -> IpcResult<Value> {
    let engine = state.engine.clone();
    tokio::task::spawn_blocking(move || engine.switch_branch(&name))
        .await
        .map_err(|e| IpcError::internal(format!("git_switch_branch task failed: {e}")))?
}

#[tauri::command]
pub async fn git_create_branch(
    state: State<'_, AppState>,
    name: String,
    from_ref: Option<String>,
    checkout: Option<bool>,
) -> IpcResult<Value> {
    let engine = state.engine.clone();
    let co = checkout.unwrap_or(false);
    tokio::task::spawn_blocking(move || engine.create_branch(&name, from_ref.as_deref(), co))
        .await
        .map_err(|e| IpcError::internal(format!("git_create_branch task failed: {e}")))?
}

#[tauri::command]
pub async fn git_delete_branch(
    state: State<'_, AppState>,
    name: String,
    _force: Option<bool>,
) -> IpcResult<DeleteBranchResponse> {
    let engine = state.engine.clone();
    tokio::task::spawn_blocking(move || engine.delete_branch(&name))
        .await
        .map_err(|e| IpcError::internal(format!("git_delete_branch task failed: {e}")))?
}

#[tauri::command]
pub async fn git_create_checkpoint(
    state: State<'_, AppState>,
    name: Option<String>,
    message: Option<String>,
    project_fingerprint: Option<String>,
    session_slug: Option<String>,
) -> IpcResult<Value> {
    state
        .engine
        .create_checkpoint(
            name.as_deref(),
            message.as_deref(),
            project_fingerprint.as_deref(),
            session_slug.as_deref(),
        )
        .await
}

#[tauri::command]
pub async fn git_merge(
    app: AppHandle,
    state: State<'_, AppState>,
    ref_name: String,
    _message: Option<String>,
    dry_run: Option<bool>,
) -> IpcResult<Value> {
    emit_git_op(&app, "merge", true, None);
    let engine = state.engine.clone();
    let dr = dry_run.unwrap_or(false);
    let res = tokio::task::spawn_blocking(move || engine.merge_branch(&ref_name, dr))
        .await
        .map_err(|e| IpcError::internal(format!("git_merge task failed: {e}")))?;
    emit_git_op(&app, "merge", false, None);
    res
}

#[tauri::command]
pub async fn git_pull(
    app: AppHandle,
    state: State<'_, AppState>,
    remote_name: Option<String>,
    _branch: Option<String>,
    _auto_merge: Option<bool>,
) -> IpcResult<Value> {
    let resolved_name = remotes::resolve_target_remote_name(&state.paths, remote_name.as_deref())?;
    let lock_key = remotes::remote_sync_lock_key(&state.paths, &resolved_name);
    let Some(_guard) = remotes::RemoteSyncGuard::try_acquire(lock_key) else {
        return Ok(remotes::already_in_progress_sync_json(&resolved_name));
    };

    let mut op_guard = ManualSyncOpGuard::start(
        app.clone(),
        "pull",
        Some(
            state
                .sync_service
                .phase_reset_guard(Some(resolved_name.clone())),
        ),
    );
    let pull_gen = state
        .sync_service
        .set_manual_remote_pulling(&resolved_name)
        .await;
    let pull_cb = state
        .sync_service
        .make_pull_progress_callback(resolved_name.clone(), pull_gen);

    let pull_res = match std::panic::AssertUnwindSafe(remotes::pull_remote_with_progress(
        &state.paths,
        &state.engine,
        Some(&resolved_name),
        Some(pull_cb),
    ))
    .catch_unwind()
    .await
    {
        Ok(res) => res,
        Err(panic_payload) => {
            let panic_msg = crate::sync_service::format_panic_payload(panic_payload.as_ref());
            let msg = format!("[pull] manual remote={resolved_name} panicked: {panic_msg}");
            eprintln!("{msg}");
            crate::sync_service::append_sync_log(&state.paths.v2_sync_log_path, &msg);
            Err(IpcError::internal(format!(
                "Manual remote pull panicked: {panic_msg}"
            )))
        }
    };

    let pull_stats = match &pull_res {
        Ok((_name, rep)) => {
            let stats = state
                .sync_service
                .finish_manual_remote_pull(&resolved_name, Ok(rep))
                .await;
            op_guard.disarm_phase_guard();
            Some(stats)
        }
        Err(err) => {
            let _ = state
                .sync_service
                .finish_manual_remote_pull(&resolved_name, Err(err))
                .await;
            op_guard.disarm_phase_guard();
            None
        }
    };

    op_guard.finish();

    pull_res.map(|(_name, rep)| {
        let mut val = remotes::pull_report_to_json(&resolved_name, &rep);
        if let (Some(obj), Some(stats)) = (val.as_object_mut(), pull_stats) {
            obj.insert("pulledSessions".to_string(), json!(stats.pulled_sessions));
            obj.insert("pulledTurns".to_string(), json!(stats.pulled_turns));
            if stats.pulled_sessions > 0 {
                obj.insert("pulled".to_string(), Value::Bool(true));
                obj.insert("updated".to_string(), Value::Bool(true));
            }
        }
        val
    })
}

#[tauri::command]
pub async fn git_push(
    app: AppHandle,
    state: State<'_, AppState>,
    remote_name: Option<String>,
    _branch: Option<String>,
    _force: Option<bool>,
    _auto_fork_on_diverge: Option<bool>,
) -> IpcResult<Value> {
    emit_git_op(&app, "push", true, None);
    let res = remotes::push_remote(&state.paths, &state.engine, remote_name.as_deref()).await;
    emit_git_op(&app, "push", false, None);
    res.map(|(remote, rep)| {
        if rep.events_pushed > 0 || rep.wire_bytes_uploaded > 0 {
            emit_quota_invalidated(&app, Some(&remote));
        }
        remotes::push_report_to_json(&remote, &rep)
    })
}

#[tauri::command]
pub async fn git_sync(
    app: AppHandle,
    state: State<'_, AppState>,
    remote_name: Option<String>,
    _branch: Option<String>,
    commit_first: Option<bool>,
    _auto_merge: Option<bool>,
    _auto_fork_on_diverge: Option<bool>,
) -> IpcResult<Value> {
    let resolved_name = remotes::resolve_target_remote_name(&state.paths, remote_name.as_deref())?;
    let lock_key = remotes::remote_sync_lock_key(&state.paths, &resolved_name);
    let Some(_guard) = remotes::RemoteSyncGuard::try_acquire(lock_key) else {
        return Ok(remotes::already_in_progress_sync_json(&resolved_name));
    };

    let mut op_guard = ManualSyncOpGuard::start(
        app.clone(),
        "sync",
        Some(
            state
                .sync_service
                .phase_reset_guard(Some(resolved_name.clone())),
        ),
    );
    let do_commit_first = commit_first.unwrap_or(true);
    let _initial_gen = state
        .sync_service
        .begin_manual_remote_sync(
            &resolved_name,
            if do_commit_first {
                "snapshotting"
            } else {
                "pulling"
            },
        )
        .await;

    let mut local_snapshot: Option<Value> = None;
    if do_commit_first {
        match std::panic::AssertUnwindSafe(state.engine.snapshot_now(IngestSessionsParams {
            all: true,
            include_native_mirror: true,
            force: false,
            ..Default::default()
        }))
        .catch_unwind()
        .await
        {
            Ok(Ok(snap)) => {
                local_snapshot = Some(snap);
            }
            Ok(Err(err)) => {
                let readable = crate::sync_service::format_ipc_error_readable(&err);
                let msg = format!(
                    "[sync] manual remote={resolved_name} local snapshot warning (continuing remote sync): {readable}"
                );
                eprintln!("{msg}");
                crate::sync_service::append_sync_log(&state.paths.v2_sync_log_path, &msg);
            }
            Err(panic_payload) => {
                let panic_msg = crate::sync_service::format_panic_payload(panic_payload.as_ref());
                let msg = format!(
                    "[sync] manual remote={resolved_name} local snapshot panicked (continuing remote sync): {panic_msg}"
                );
                eprintln!("{msg}");
                crate::sync_service::append_sync_log(&state.paths.v2_sync_log_path, &msg);
            }
        }
    }

    let sync_gen = state
        .sync_service
        .set_manual_remote_pulling(&resolved_name)
        .await;
    let pull_progress_cb = state
        .sync_service
        .make_pull_progress_callback(resolved_name.clone(), sync_gen);
    let push_progress_cb = state
        .sync_service
        .make_upload_progress_callback(resolved_name.clone(), sync_gen);

    let sync_res = match std::panic::AssertUnwindSafe(
        remotes::sync_remote_bidirectional_with_held_guard(
            &state.paths,
            &state.engine,
            Some(&resolved_name),
            Some(pull_progress_cb),
            Some(push_progress_cb),
        ),
    )
    .catch_unwind()
    .await
    {
        Ok(res) => res,
        Err(panic_payload) => {
            let panic_msg = crate::sync_service::format_panic_payload(panic_payload.as_ref());
            let msg = format!("[sync] manual remote={resolved_name} panicked: {panic_msg}");
            eprintln!("{msg}");
            crate::sync_service::append_sync_log(&state.paths.v2_sync_log_path, &msg);
            Err(IpcError::internal(format!(
                "Manual remote sync panicked: {panic_msg}"
            )))
        }
    };

    let pull_stats = match &sync_res {
        Ok((_name, rep)) => {
            let stats = state
                .sync_service
                .finish_manual_remote_sync(&resolved_name, Ok(rep))
                .await;
            op_guard.disarm_phase_guard();
            if rep.push.events_pushed > 0 || rep.push.wire_bytes_uploaded > 0 {
                emit_quota_invalidated(&app, Some(&resolved_name));
            }
            Some(stats)
        }
        Err(err) => {
            let _ = state
                .sync_service
                .finish_manual_remote_sync(&resolved_name, Err(err))
                .await;
            op_guard.disarm_phase_guard();
            None
        }
    };

    op_guard.finish();

    let local_committed = local_snapshot
        .as_ref()
        .and_then(|s| s.get("committed"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let already_mirrored_via_pull = pull_stats
        .as_ref()
        .is_some_and(|stats| stats.pulled_sessions > 0);
    if local_committed
        && !already_mirrored_via_pull
        && state.engine.has_cross_agent_auto_mirror_enabled()
    {
        state.sync_service.run_auto_mirror_isolated().await;
    }

    sync_res.map(|(_name, rep)| {
        let mut val = remotes::bidirectional_report_to_json(&resolved_name, &rep);
        if let Some(obj) = val.as_object_mut() {
            obj.insert(
                "localSnapshot".to_string(),
                local_snapshot.unwrap_or(Value::Null),
            );
            if let Some(stats) = pull_stats {
                obj.insert("pulledSessions".to_string(), json!(stats.pulled_sessions));
                obj.insert("pulledTurns".to_string(), json!(stats.pulled_turns));
            }
        }
        val
    })
}

// ---------------------------------------------------------------------------
// 3.5 Remotes / Upload Destinations
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn list_remotes(state: State<'_, AppState>) -> IpcResult<ListRemotesResponse> {
    let paths = state.paths.clone();
    tokio::task::spawn_blocking(move || remotes::list_remotes_sync(&paths))
        .await
        .map_err(|e| IpcError::internal(format!("list_remotes task failed: {e}")))?
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn upsert_remote(
    state: State<'_, AppState>,
    name: String,
    mode: String,
    provider: String,
    url: String,
    set_as_default: Option<bool>,
    endpoint: Option<String>,
    region: Option<String>,
    account_id: Option<String>,
    access_key_id: Option<String>,
    secret_access_key: Option<String>,
    session_token: Option<String>,
    username: Option<String>,
    password: Option<String>,
    bearer_token: Option<String>,
    client_id: Option<String>,
    client_secret: Option<String>,
    refresh_token: Option<String>,
    access_token: Option<String>,
    account_email: Option<String>,
    root_folder_id: Option<String>,
    encryption_passphrase: Option<String>,
    clear_encryption: Option<bool>,
    init_local_bare_repo: Option<bool>,
    quota: Option<RemoteQuotaPolicy>,
    hydration_mode: Option<String>,
    enc_tier: Option<String>,
) -> IpcResult<ConfiguredRemote> {
    let result = remotes::upsert_remote(
        &state.paths,
        UpsertRemoteParams {
            name,
            mode,
            provider,
            url,
            set_as_default,
            endpoint,
            region,
            account_id,
            access_key_id,
            secret_access_key,
            session_token,
            username,
            password,
            bearer_token,
            client_id,
            client_secret,
            refresh_token,
            access_token,
            account_email,
            root_folder_id,
            encryption_passphrase,
            clear_encryption,
            init_local_bare_repo,
            quota,
            hydration_mode,
            enc_tier,
        },
    )
    .await?;
    state.sync_service.reload_config_from_disk().await;
    Ok(result)
}

#[tauri::command]
pub async fn remove_remote(
    state: State<'_, AppState>,
    name: String,
) -> IpcResult<RemoveRemoteResponse> {
    let res = remotes::remove_remote(&state.paths, name).await?;
    state.sync_service.reload_config_from_disk().await;
    Ok(res)
}

#[tauri::command]
pub async fn set_default_remote(
    state: State<'_, AppState>,
    name: String,
) -> IpcResult<SetDefaultRemoteResponse> {
    let paths = state.paths.clone();
    let res = tokio::task::spawn_blocking(move || remotes::set_default_remote_sync(&paths, &name))
        .await
        .map_err(|e| IpcError::internal(format!("set_default_remote task failed: {e}")))??;
    state.sync_service.reload_config_from_disk().await;
    Ok(res)
}

#[tauri::command]
pub async fn verify_remote(
    state: State<'_, AppState>,
    name: Option<String>,
) -> IpcResult<VerifyRemoteResponse> {
    remotes::verify_remote(&state.paths, name).await
}

#[tauri::command]
pub async fn clear_remote_credentials(
    state: State<'_, AppState>,
    name: String,
) -> IpcResult<ClearRemoteCredentialsResponse> {
    let paths = state.paths.clone();
    tokio::task::spawn_blocking(move || remotes::clear_remote_credentials_sync(&paths, &name))
        .await
        .map_err(|e| IpcError::internal(format!("clear_remote_credentials task failed: {e}")))?
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn mount_cloudflare_oauth(
    state: State<'_, AppState>,
    bucket: String,
    prefix: Option<String>,
    remote_name: Option<String>,
    passphrase: Option<String>,
    relogin: Option<bool>,
    pull_after: Option<bool>,
    quota: Option<RemoteQuotaPolicy>,
) -> IpcResult<MountCloudflareOauthResponse> {
    let res = remotes::mount_cloudflare_oauth(
        &state.paths,
        &state.engine,
        bucket,
        prefix,
        remote_name,
        passphrase,
        relogin,
        pull_after,
        quota,
    )
    .await?;
    state.sync_service.reload_config_from_disk().await;
    Ok(res)
}

#[tauri::command]
pub async fn mount_google_drive_oauth(
    state: State<'_, AppState>,
    input: MountGoogleDriveOauthInput,
) -> IpcResult<MountGoogleDriveOauthResponse> {
    let res = remotes::mount_google_drive_oauth(&state.paths, input).await?;
    state.sync_service.reload_config_from_disk().await;
    Ok(res)
}

#[tauri::command]
pub async fn cancel_google_drive_oauth() -> IpcResult<bool> {
    Ok(remotes::cancel_google_drive_oauth().await)
}

#[tauri::command]
pub async fn get_remote_quota(
    state: State<'_, AppState>,
    remote_name: Option<String>,
    force_refresh: Option<bool>,
) -> IpcResult<RemoteQuotaReport> {
    remotes::get_remote_quota_with_options(
        &state.paths,
        remote_name,
        force_refresh.unwrap_or(false),
    )
    .await
}

#[tauri::command]
pub async fn set_remote_quota(
    state: State<'_, AppState>,
    remote_name: String,
    policy: RemoteQuotaPolicy,
) -> IpcResult<RemoteQuotaPolicy> {
    let paths = state.paths.clone();
    tokio::task::spawn_blocking(move || remotes::set_remote_quota_sync(&paths, &remote_name, &policy))
        .await
        .map_err(|e| IpcError::internal(format!("set_remote_quota task failed: {e}")))?
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn rotate_remote(
    state: State<'_, AppState>,
    remote_name: Option<String>,
    dry_run: Option<bool>,
    compact_bundles: Option<bool>,
    prune_orphans: Option<bool>,
    evict_oldest_blobs: Option<bool>,
    max_age_days: Option<u64>,
    keep_bundles: Option<u64>,
    target_percent: Option<u64>,
) -> IpcResult<RemoteRotateResult> {
    remotes::rotate_remote(
        &state.paths,
        remote_name,
        dry_run,
        compact_bundles,
        prune_orphans,
        evict_oldest_blobs,
        max_age_days,
        keep_bundles,
        target_percent,
    )
    .await
}

#[tauri::command]
pub async fn check_tool_availability() -> IpcResult<ToolAvailabilityResponse> {
    tokio::task::spawn_blocking(move || Ok(check_tools_sync()))
        .await
        .map_err(|e| IpcError::internal(format!("check_tool_availability task failed: {e}")))?
}

// ---------------------------------------------------------------------------
// 3.6 Updates & System Utilities
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn update_get_state(state: State<'_, AppState>) -> IpcResult<DesktopUpdateState> {
    Ok(state.updater.get_state().await)
}

#[tauri::command]
pub async fn update_check(
    app: AppHandle,
    state: State<'_, AppState>,
    manual: Option<bool>,
) -> IpcResult<DesktopUpdateState> {
    let app_for_emit = app.clone();
    let res = state
        .updater
        .check_for_updates(manual.unwrap_or(true), move |st| {
            let _ = app_for_emit.emit("update:state-changed", st);
        })
        .await?;
    refresh_tray_menu(&app);
    Ok(res)
}

#[tauri::command]
pub async fn update_download(
    app: AppHandle,
    state: State<'_, AppState>,
) -> IpcResult<DesktopUpdateState> {
    let app_for_emit = app.clone();
    let res = state
        .updater
        .download_and_stage(move |st| {
            let _ = app_for_emit.emit("update:state-changed", st);
        })
        .await?;
    refresh_tray_menu(&app);
    Ok(res)
}

#[tauri::command]
pub async fn update_cancel(
    app: AppHandle,
    state: State<'_, AppState>,
) -> IpcResult<DesktopUpdateState> {
    let st = state.updater.cancel_download().await;
    let _ = app.emit("update:state-changed", &st);
    refresh_tray_menu(&app);
    Ok(st)
}

#[tauri::command]
pub async fn update_install_and_restart(
    app: AppHandle,
    state: State<'_, AppState>,
) -> IpcResult<UpdateLaunchResponse> {
    let launched = state.updater.apply_staged_update(true).await?;
    if launched {
        state.explicit_quit.store(true, Ordering::SeqCst);
        let app_clone = app.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(120)).await;
            app_clone.exit(0);
        });
    }
    Ok(UpdateLaunchResponse { launched })
}

#[tauri::command]
pub async fn update_snooze(
    app: AppHandle,
    state: State<'_, AppState>,
    days: Option<u64>,
) -> IpcResult<DesktopUpdateState> {
    let st = state.updater.snooze(days.unwrap_or(3)).await?;
    let _ = app.emit("update:state-changed", &st);
    Ok(st)
}

#[tauri::command]
pub async fn update_skip_version(
    app: AppHandle,
    state: State<'_, AppState>,
    version: Option<String>,
) -> IpcResult<DesktopUpdateState> {
    let st = state.updater.skip_version(version).await?;
    let _ = app.emit("update:state-changed", &st);
    Ok(st)
}

#[tauri::command]
pub async fn pick_directory(
    app: AppHandle,
    title: Option<String>,
    default_path: Option<String>,
) -> IpcResult<PickDirectoryResponse> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let mut builder = app.dialog().file();
    if let Some(t) = title.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        builder = builder.set_title(t);
    }
    if let Some(dp) = default_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let p = expand_tilde(dp);
        if p.exists() {
            builder = builder.set_directory(p);
        }
    }
    builder.pick_folder(move |picked| {
        let resolved = picked
            .and_then(|fp| fp.into_path().ok())
            .map(|p| p.to_string_lossy().into_owned());
        let _ = tx.send(resolved);
    });
    let path = rx.await.unwrap_or(None);
    Ok(PickDirectoryResponse { path })
}

pub fn validate_external_http_url(raw: &str) -> IpcResult<Url> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(IpcError::invalid_input("Invalid external URL."));
    }
    let parsed = Url::parse(trimmed)
        .map_err(|_| IpcError::invalid_input(format!("Malformed URL: \"{raw}\"")))?;
    if !matches!(parsed.scheme(), "https" | "http") {
        return Err(IpcError::invalid_input(format!(
            "Refusing non-HTTP(S) URL scheme \"{}\"",
            parsed.scheme()
        )));
    }
    Ok(parsed)
}

#[tauri::command]
pub async fn open_external_url(url: String) -> IpcResult<OkResponse> {
    let validated = validate_external_http_url(&url)?;
    let url_str = validated.to_string();

    tokio::task::spawn_blocking(move || -> IpcResult<OkResponse> {
        #[cfg(target_os = "macos")]
        let status = std::process::Command::new("/usr/bin/open")
            .arg(&url_str)
            .status()?;
        #[cfg(target_os = "windows")]
        let status = std::process::Command::new("rundll32")
            .args(["url.dll,FileProtocolHandler", &url_str])
            .status()?;
        #[cfg(target_os = "linux")]
        let status = std::process::Command::new("xdg-open")
            .arg(&url_str)
            .status()?;
        #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
        return Err(IpcError::new(
            "UNSUPPORTED",
            "Opening URLs is unsupported on this OS",
        ));

        Ok(OkResponse {
            ok: status.success(),
        })
    })
    .await
    .map_err(|e| IpcError::internal(format!("open_external_url failed: {e}")))?
}

pub fn canonicalize_reveal_target(path: &str) -> IpcResult<PathBuf> {
    let trimmed = path.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(IpcError::invalid_input("Path cannot be empty."));
    }
    let raw_target: PathBuf = expand_tilde(trimmed);
    if !raw_target.exists() {
        return Err(IpcError::not_found(format!(
            "Path does not exist: {}",
            raw_target.display()
        )));
    }
    let canonical = std::fs::canonicalize(&raw_target).map_err(|e| {
        IpcError::io(
            format!("Failed to canonicalize path {}", raw_target.display()),
            e,
        )
    })?;
    #[cfg(windows)]
    let canonical = {
        let s = canonical.to_string_lossy();
        if let Some(stripped) = s.strip_prefix(r"\\?\") {
            PathBuf::from(stripped)
        } else {
            canonical
        }
    };
    Ok(canonical)
}

#[tauri::command]
pub async fn reveal_in_file_manager(path: String) -> IpcResult<OkResponse> {
    let target = canonicalize_reveal_target(&path)?;

    tokio::task::spawn_blocking(move || -> IpcResult<OkResponse> {
        #[cfg(target_os = "macos")]
        let status = {
            let mut cmd = std::process::Command::new("/usr/bin/open");
            if target.is_file() {
                cmd.arg("-R");
            }
            cmd.arg(&target).status()?
        };
        #[cfg(target_os = "windows")]
        let status = {
            let mut cmd = std::process::Command::new("explorer");
            if target.is_file() {
                cmd.arg(format!("/select,{}", target.display()));
            } else {
                cmd.arg(&target);
            }
            cmd.status()?
        };
        #[cfg(target_os = "linux")]
        let status = {
            let dir = if target.is_file() {
                target.parent().unwrap_or(&target)
            } else {
                target.as_path()
            };
            std::process::Command::new("xdg-open").arg(dir).status()?
        };
        #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
        return Err(IpcError::new(
            "UNSUPPORTED",
            "Reveal in file manager unsupported on this OS",
        ));

        Ok(OkResponse {
            ok: status.success(),
        })
    })
    .await
    .map_err(|e| IpcError::internal(format!("reveal_in_file_manager failed: {e}")))?
}

// ---------------------------------------------------------------------------
// 3.7 Popover & Main Window Handoff
// ---------------------------------------------------------------------------

pub fn build_navigate_event(
    view: Option<String>,
    harness: Option<String>,
    tab: Option<String>,
    open_update_modal: Option<bool>,
) -> Option<NavigateEvent> {
    let normalized_view = view.map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
    let resolved_view = match normalized_view {
        Some(v) => v,
        None if open_update_modal == Some(true) => "settings".to_string(),
        None => return None,
    };
    let normalized_harness = harness
        .map(|h| h.trim().to_string())
        .filter(|h| !h.is_empty());
    let normalized_tab = tab
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .or_else(|| {
            if open_update_modal == Some(true) && resolved_view == "settings" {
                Some("updates".to_string())
            } else {
                None
            }
        });
    Some(NavigateEvent {
        view: resolved_view,
        tab: normalized_tab,
        open_update_modal,
        harness: normalized_harness,
    })
}

#[tauri::command]
pub async fn open_main_window(
    app: AppHandle,
    view: Option<String>,
    harness: Option<String>,
    tab: Option<String>,
    open_update_modal: Option<bool>,
) -> IpcResult<()> {
    hide_popover_window(&app);
    show_main_window(&app);
    if let Some(payload) = build_navigate_event(view, harness, tab, open_update_modal) {
        emit_navigate_main(&app, &payload);
    }
    Ok(())
}

#[tauri::command]
pub async fn hide_popover(app: AppHandle) -> IpcResult<()> {
    hide_popover_window(&app);
    Ok(())
}

/// Pure state helper updating the popover pin flag and returning the persisted state.
pub fn apply_popover_pinned(
    flag: &std::sync::atomic::AtomicBool,
    pinned: bool,
) -> SetPopoverPinnedResult {
    flag.store(pinned, Ordering::SeqCst);
    SetPopoverPinnedResult {
        pinned: flag.load(Ordering::SeqCst),
    }
}

#[tauri::command]
pub async fn set_popover_pinned(
    state: State<'_, AppState>,
    pinned: bool,
) -> IpcResult<SetPopoverPinnedResult> {
    Ok(apply_popover_pinned(&state.popover_pinned, pinned))
}

#[tauri::command]
pub async fn set_popover_appearance(app: AppHandle, theme: String) -> IpcResult<()> {
    #[cfg(target_os = "macos")]
    {
        use tauri::Manager;
        if let Some(popover) = app.get_webview_window(crate::tray::POPOVER_WINDOW_LABEL) {
            crate::tray::set_macos_popover_appearance(&popover, &theme);
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (app, theme);
    Ok(())
}

#[tauri::command]
pub async fn get_activity_heatmap(
    state: State<'_, AppState>,
    harness: Option<String>,
    days: Option<u32>,
) -> IpcResult<ActivityHeatmapReport> {
    let engine = state.engine.clone();
    tokio::task::spawn_blocking(move || engine.get_activity_heatmap(harness.as_deref(), days))
        .await
        .map_err(|e| IpcError::internal(format!("get_activity_heatmap task failed: {e}")))?
}

#[tauri::command]
pub async fn quit_app(app: AppHandle, state: State<'_, AppState>) -> IpcResult<()> {
    state.explicit_quit.store(true, Ordering::SeqCst);
    let _ = state.sync_service.stop(false).await;
    if state.updater.has_staged_update().await {
        let _ = state.updater.apply_staged_update(false).await;
    }
    app.exit(0);
    Ok(())
}

// ---------------------------------------------------------------------------
// 3.8 Permissions & First-Run Onboarding
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn get_permissions_status(
    app: AppHandle,
    state: State<'_, AppState>,
) -> IpcResult<PermissionsStatusReport> {
    let login_item_enabled = app.autolaunch().is_enabled().unwrap_or(false);
    let paths = state.paths.clone();
    let platform = current_platform_name();
    tokio::task::spawn_blocking(move || {
        Ok(permissions::build_permissions_status_report(
            &paths,
            platform,
            login_item_enabled,
        ))
    })
    .await
    .map_err(|e| IpcError::internal(format!("get_permissions_status task failed: {e}")))?
}

#[tauri::command]
pub async fn open_system_permission_settings(
    pane: PermissionPane,
) -> IpcResult<OpenPermissionSettingsResponse> {
    tokio::task::spawn_blocking(move || Ok(permissions::open_permission_settings(pane)))
        .await
        .map_err(|e| {
            IpcError::internal(format!("open_system_permission_settings task failed: {e}"))
        })?
}

#[tauri::command]
pub async fn complete_onboarding(
    app: AppHandle,
    state: State<'_, AppState>,
    start_daemon: Option<bool>,
    enable_autostart: Option<bool>,
    init_if_needed: Option<bool>,
    harness_overrides: Option<HashMap<String, bool>>,
) -> IpcResult<CompleteOnboardingResponse> {
    let want_daemon = start_daemon.unwrap_or(true);
    let paths_for_prefs = state.paths.clone();
    let saved_prefs = tokio::task::spawn_blocking(move || {
        persist_onboarding_completed(&paths_for_prefs, want_daemon)
    })
    .await
    .map_err(|e| IpcError::internal(format!("Onboarding persistence task failed: {e}")))??;

    let was_initialized = state.paths.is_initialized();
    if init_if_needed == Some(true) && !was_initialized {
        match state.engine.init_huma(None, None, None).await {
            Ok(_) => {
                if let Some(lang) = saved_prefs.language_fallback.clone() {
                    let paths_for_lang = state.paths.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        let _ = set_language_sync(&paths_for_lang, &lang);
                    })
                    .await;
                }
            }
            Err(err) => {
                eprintln!("warning: onboarding init_huma failed: {err}");
            }
        }
    }

    let initialized = state.paths.is_initialized();

    // Persist any unchecked/overridden harness enabled flags into config.json AFTER init
    // and STRICTLY BEFORE starting the background sync service so opted-out agents are never scanned.
    if initialized {
        if let Some(overrides) = harness_overrides.filter(|m| !m.is_empty()) {
            let paths_for_harnesses = state.paths.clone();
            tokio::task::spawn_blocking(move || {
                apply_harness_overrides(&paths_for_harnesses, &overrides)
            })
            .await
            .map_err(|e| IpcError::internal(format!("Harness overrides task failed: {e}")))??;
        }
    }

    if enable_autostart == Some(true) {
        let _ = app.autolaunch().enable();
    }
    let autostart_enabled = app.autolaunch().is_enabled().unwrap_or(false);

    let mut daemon_started = false;
    if want_daemon && initialized {
        let current = state.sync_service.status().await;
        if current.running {
            daemon_started = true;
            let _ = app.emit("daemon:state-changed", &current);
        } else {
            match state.sync_service.start(None, None, None, None).await {
                Ok(report) => {
                    daemon_started = report.running;
                    let _ = app.emit("daemon:state-changed", &report);
                }
                Err(err) => {
                    eprintln!("warning: onboarding start sync service failed: {err}");
                }
            }
        }
    }

    let _ = app.emit("harnesses:changed", ());
    refresh_tray_menu(&app);

    Ok(CompleteOnboardingResponse {
        onboarding_completed: true,
        initialized,
        daemon_started,
        autostart_enabled,
    })
}

#[tauri::command]
pub async fn reset_onboarding(
    app: AppHandle,
    state: State<'_, AppState>,
) -> IpcResult<ResetOnboardingResponse> {
    let paths = state.paths.clone();
    let prefs = tokio::task::spawn_blocking(move || persist_onboarding_reset(&paths))
        .await
        .map_err(|e| IpcError::internal(format!("Reset onboarding task failed: {e}")))??;
    refresh_tray_menu(&app);
    Ok(ResetOnboardingResponse {
        onboarding_completed: prefs.onboarding_completed,
    })
}

// ---------------------------------------------------------------------------
// 3.9 Desktop Self-Uninstall
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn preview_uninstall(
    state: State<'_, AppState>,
    options: Option<UninstallOptions>,
) -> IpcResult<UninstallPreviewResponse> {
    let paths = state.paths.clone();
    let opts = options.unwrap_or_default();
    tokio::task::spawn_blocking(move || uninstall::preview_uninstall_sync(&paths, &opts))
        .await
        .map_err(|e| IpcError::internal(format!("preview_uninstall task failed: {e}")))?
}

#[tauri::command]
pub async fn execute_uninstall(
    app: AppHandle,
    state: State<'_, AppState>,
    options: Option<UninstallOptions>,
) -> IpcResult<UninstallExecuteResponse> {
    let opts = options.unwrap_or_default();
    let user_home = crate::paths::user_home_dir();

    if opts.purge_data {
        uninstall::validate_huma_home_purge_target(&state.paths.home, &user_home)?;
    }

    let daemon_was_running = state
        .sync_service
        .stop(true)
        .await
        .map(|r| r.was_running)
        .unwrap_or(false);

    let _ = app.autolaunch().disable();

    let paths = state.paths.clone();
    let current_exe = std::env::current_exe().ok();
    let res = tokio::task::spawn_blocking(move || {
        uninstall::execute_uninstall_files_sync(
            &paths,
            &user_home,
            current_exe.as_deref(),
            true,
            &opts,
            daemon_was_running,
            true,
        )
    })
    .await
    .map_err(|e| IpcError::internal(format!("execute_uninstall task failed: {e}")))??;

    state.explicit_quit.store(true, Ordering::SeqCst);
    let app_clone = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        app_clone.exit(0);
    });

    Ok(res)
}

// ---------------------------------------------------------------------------
// 3.10 New Huma v2 Pure-Rust IPC Commands (#47 / #53)
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn hydrate_head(
    state: State<'_, AppState>,
    session_id: String,
    head_id: String,
    remote_name: Option<String>,
) -> IpcResult<HydrateHeadResult> {
    match state
        .engine
        .hydrate_head(&session_id, &head_id, remote_name.as_deref())
        .await
    {
        Ok(res) => Ok(res),
        Err(cloud_err) => {
            if remote_name.is_none() {
                if let Ok(ts_res) = state
                    .tailscale
                    .hydrate_head_chunks(&session_id, &head_id)
                    .await
                {
                    if ts_res.hydrated {
                        return Ok(ts_res);
                    }
                }
            }
            Err(cloud_err)
        }
    }
}

#[tauri::command]
pub async fn synthesize_heads(
    state: State<'_, AppState>,
    session_id: String,
    source_head_ids: Vec<String>,
    title: Option<String>,
    summary: Option<String>,
    target_harness: Option<String>,
) -> IpcResult<SynthesizeHeadsResult> {
    let engine = state.engine.clone();
    tokio::task::spawn_blocking(move || {
        engine.synthesize_heads(&session_id, source_head_ids, title, summary, target_harness)
    })
    .await
    .map_err(|e| IpcError::internal(format!("synthesize_heads task failed: {e}")))?
}

pub(crate) async fn search_sessions_impl(
    engine: std::sync::Arc<crate::engine::V2Engine>,
    query: String,
    project_fingerprint: Option<String>,
    harness: Option<String>,
    limit: Option<usize>,
) -> IpcResult<SearchSessionsResult> {
    let lim = limit.unwrap_or(50);
    tokio::task::spawn_blocking(move || {
        engine.search_sessions(
            &query,
            project_fingerprint.as_deref(),
            harness.as_deref(),
            lim,
        )
    })
    .await
    .map_err(|e| IpcError::internal(format!("search_sessions task failed: {e}")))?
}

#[tauri::command]
pub async fn search_sessions(
    state: State<'_, AppState>,
    query: String,
    project_fingerprint: Option<String>,
    harness: Option<String>,
    limit: Option<usize>,
) -> IpcResult<SearchSessionsResult> {
    search_sessions_impl(state.engine.clone(), query, project_fingerprint, harness, limit).await
}

#[tauri::command]
pub async fn get_dlp_audit(
    state: State<'_, AppState>,
    session_id: Option<String>,
    head_id: Option<String>,
    limit: Option<usize>,
) -> IpcResult<Vec<DlpAuditEventItem>> {
    let engine = state.engine.clone();
    let lim = limit.unwrap_or(100);
    tokio::task::spawn_blocking(move || {
        engine.get_dlp_audit(session_id.as_deref(), head_id.as_deref(), lim)
    })
    .await
    .map_err(|e| IpcError::internal(format!("get_dlp_audit task failed: {e}")))?
}

#[tauri::command]
pub async fn get_v1_migration_status(
    state: State<'_, AppState>,
) -> IpcResult<V1MigrationStatus> {
    let engine = state.engine.clone();
    tokio::task::spawn_blocking(move || Ok(engine.get_v1_migration_status()))
        .await
        .map_err(|e| IpcError::internal(format!("get_v1_migration_status task failed: {e}")))?
}

#[tauri::command]
pub async fn run_v1_migration(
    state: State<'_, AppState>,
    passphrase: Option<String>,
    overwrite: Option<bool>,
) -> IpcResult<V1MigrationReport> {
    let engine = state.engine.clone();
    let ow = overwrite.unwrap_or(false);
    tokio::task::spawn_blocking(move || engine.run_v1_migration(passphrase.as_deref(), ow))
        .await
        .map_err(|e| IpcError::internal(format!("run_v1_migration task failed: {e}")))?
}

#[tauri::command]
pub async fn export_git_layout(
    state: State<'_, AppState>,
    out_dir: String,
    project_fingerprint: Option<String>,
    session_id: Option<String>,
    head_id: Option<String>,
    include_archived: Option<bool>,
) -> IpcResult<ExportGitLayoutResult> {
    let engine = state.engine.clone();
    let inc_arch = include_archived.unwrap_or(true);
    tokio::task::spawn_blocking(move || {
        engine.export_git_layout(
            &out_dir,
            project_fingerprint.as_deref(),
            session_id.as_deref(),
            head_id.as_deref(),
            inc_arch,
        )
    })
    .await
    .map_err(|e| IpcError::internal(format!("export_git_layout task failed: {e}")))?
}

#[tauri::command]
pub async fn compact_remote(
    app: AppHandle,
    state: State<'_, AppState>,
    remote_name: Option<String>,
    dry_run: Option<bool>,
    min_wal_segments: Option<usize>,
) -> IpcResult<CompactRemoteResult> {
    let dry = dry_run.unwrap_or(true);
    let res = remotes::compact_remote(
        &state.paths,
        remote_name.as_deref(),
        dry,
        min_wal_segments.unwrap_or(1),
    )
    .await?;
    if !dry && res.wal_segments_compacted > 0 {
        emit_quota_invalidated(&app, remote_name.as_deref());
    }
    Ok(res)
}

#[tauri::command]
pub async fn gc_remote(
    app: AppHandle,
    state: State<'_, AppState>,
    remote_name: Option<String>,
    dry_run: Option<bool>,
    grace_days: Option<u32>,
    prune_old_wals: Option<bool>,
    prune_orphan_chunks: Option<bool>,
) -> IpcResult<GcRemoteResult> {
    let dry = dry_run.unwrap_or(true);
    let res = remotes::gc_remote(
        &state.paths,
        remote_name.as_deref(),
        dry,
        grace_days.unwrap_or(7),
        prune_old_wals.unwrap_or(true),
        prune_orphan_chunks.unwrap_or(true),
    )
    .await?;
    if !dry && (res.wals_deleted > 0 || res.chunks_deleted > 0 || res.bytes_reclaimed > 0) {
        emit_quota_invalidated(&app, remote_name.as_deref());
    }
    Ok(res)
}

#[tauri::command]
pub async fn compact_local_storage(
    state: State<'_, AppState>,
    dry_run: Option<bool>,
    keep_recent_hours: Option<u64>,
    prune_orphan_cas: Option<bool>,
) -> IpcResult<LocalCoalesceResult> {
    let engine = state.engine.clone();
    let sync_log_path = state.paths.v2_sync_log_path.clone();
    let dry = dry_run.unwrap_or(false);
    let keep_hours = keep_recent_hours.unwrap_or(huma_core::DEFAULT_KEEP_RECENT_HOURS);
    let prune = prune_orphan_cas.unwrap_or(true);
    let res = tokio::task::spawn_blocking(move || {
        engine.compact_local_storage(dry, keep_hours, prune)
    })
    .await
    .map_err(|e| IpcError::internal(format!("compact_local_storage task failed: {e}")))??;

    if !res.dry_run
        && (res.snapshots_removed > 0 || res.outbox_events_pruned > 0 || res.bytes_reclaimed > 0)
    {
        crate::sync_service::append_sync_log(
            &sync_log_path,
            &format!(
                "[local-coalesce] snapshots_removed={} (identical={}), outbox_pruned={}, orphan_packs={}, orphan_chunks={}, bytes_reclaimed={}",
                res.snapshots_removed,
                res.identical_snapshots_removed,
                res.outbox_events_pruned,
                res.orphan_packs_removed,
                res.orphan_chunks_removed,
                res.bytes_reclaimed,
            ),
        );
    }

    Ok(res)
}

// ---------------------------------------------------------------------------
// 3.9 Embedded Tailscale Mesh Networking & Direct Peer Sync
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn tailscale_status(state: State<'_, AppState>) -> IpcResult<TailscaleStatusReport> {
    Ok(state.tailscale.status().await)
}

#[tauri::command]
pub async fn tailscale_connect(
    state: State<'_, AppState>,
    request: Option<TailscaleConnectRequest>,
) -> IpcResult<TailscaleStatusReport> {
    state
        .tailscale
        .connect(request.unwrap_or_default())
        .await
}

#[tauri::command]
pub async fn tailscale_disconnect(state: State<'_, AppState>) -> IpcResult<TailscaleStatusReport> {
    state.tailscale.disconnect().await
}

#[tauri::command]
pub async fn tailscale_logout(state: State<'_, AppState>) -> IpcResult<TailscaleStatusReport> {
    state.tailscale.logout().await
}

#[tauri::command]
pub async fn tailscale_update_settings(
    state: State<'_, AppState>,
    patch: TailscaleSettingsPatch,
) -> IpcResult<TailscaleStatusReport> {
    state.tailscale.update_settings(patch).await
}

#[tauri::command]
pub async fn tailscale_refresh_peers(
    state: State<'_, AppState>,
) -> IpcResult<TailscaleStatusReport> {
    state.tailscale.refresh_peers().await
}

#[tauri::command]
pub async fn tailscale_sync_peer(
    app: AppHandle,
    state: State<'_, AppState>,
    peer_id: Option<String>,
) -> IpcResult<TailscaleSyncPeersResult> {
    let result = state
        .tailscale
        .sync_peers(peer_id.as_deref(), true)
        .await?;
    if result.total_pulled_sessions > 0 || result.total_pulled_turns > 0 {
        let _ = app.emit("sessions:updated", ());
        state
            .sync_service
            .trigger_auto_mirror_after_external_pull()
            .await;
    }
    Ok(result)
}

/// Helper kept for unit tests validating `StatusResponse` shape from JSON values.
pub fn status_response_from_value(paths: &crate::paths::HumaPaths, val: &Value) -> StatusResponse {
    let pending_files_count = val
        .get("pending")
        .and_then(|p| p.get("totalFiles"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let live_sessions_count = val
        .get("liveSessions")
        .and_then(Value::as_array)
        .map(|a| a.len() as u64)
        .unwrap_or(0);

    StatusResponse {
        huma_home: val
            .get("humaHome")
            .and_then(Value::as_str)
            .map(ToString::to_string)
            .unwrap_or_else(|| paths.home.to_string_lossy().into_owned()),
        device_id: val
            .get("deviceId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        branch: val
            .get("branch")
            .and_then(Value::as_str)
            .map(ToString::to_string),
        head_commit: val
            .get("headCommit")
            .and_then(Value::as_str)
            .map(ToString::to_string),
        head_short_sha: val
            .get("headShortSha")
            .and_then(Value::as_str)
            .map(ToString::to_string),
        is_clean: val.get("isClean").and_then(Value::as_bool).unwrap_or(true),
        total_projects: val
            .get("totalProjects")
            .or_else(|| val.get("projectsCount"))
            .and_then(Value::as_u64)
            .unwrap_or(0),
        total_sessions: val
            .get("totalSessions")
            .or_else(|| val.get("sessionsCount"))
            .and_then(Value::as_u64)
            .unwrap_or(0),
        pending_files_count,
        detected_harnesses: val
            .get("detectedHarnesses")
            .or_else(|| val.get("harnesses"))
            .cloned()
            .unwrap_or_else(|| json!({})),
        live_sessions_count,
    }
}
