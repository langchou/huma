use crate::cli::{
    check_tool_availability as check_tools_sync, install_bundled_cli_from_app, probe_cli_version,
    run_huma_json,
};
use crate::config::{
    apply_harness_overrides, detect_harnesses as detect_harnesses_sync, load_config,
    load_desktop_prefs, persist_onboarding_completed, persist_onboarding_reset,
    read_resource_profile, resolve_effective_locale, set_harness_enabled as set_harness_enabled_sync,
    set_language as set_language_sync, update_config as update_config_sync,
};
use crate::daemon::{
    apply_daemon_qos_for_pid, check_macos_daemon_launch_agent, get_daemon_status_sync,
    pause_daemon, read_daemon_logs_sync, resume_daemon, start_daemon, stop_daemon,
    sync_now_daemon,
};
use crate::error::{IpcError, IpcResult};
use crate::git;
use crate::paths::{
    expand_tilde, resolve_huma_cli, validate_cli_value, validate_git_ref_arg,
};
use crate::permissions;
use crate::remotes::{self, UpsertRemoteParams};
use crate::sessions;
use crate::tray::{
    emit_navigate_main, hide_popover_window, refresh_tray_menu, show_main_window,
};
use crate::uninstall;
use crate::types::{
    AppBootstrap, AutostartStatusResponse, ClearRemoteCredentialsResponse,
    CompleteOnboardingResponse, ConfigPatch, ConfiguredRemote, DaemonControlResponse,
    DaemonLogsResponse, DaemonStatusReport, DaemonStopResponse, DaemonSyncNowResponse,
    DeleteBranchResponse, DesktopUpdateState, DetectHarnessesResponse, GitCommitDetailResponse,
    GitLogResponse, GitOperationStatusEvent, GitRefsResponse, InitHumaResponse,
    InstallBundledCliResponse, ListRemotesResponse, ListSessionsResponse,
    MountCloudflareOauthResponse, MountGoogleDriveOauthInput, MountGoogleDriveOauthResponse,
    NavigateEvent, OkResponse, OpenPermissionSettingsResponse, PermissionPane,
    PermissionsStatusReport, PickDirectoryResponse, RemoteQuotaPolicy, RemoteQuotaReport,
    RemoteRotateResult, RemoveRemoteResponse, ResetOnboardingResponse, SessionDetailResponse,
    SetAutostartResponse, SetDefaultRemoteResponse, SetLanguageResponse, SetupAntigravityResponse,
    StatusResponse, ToolAvailabilityResponse, UninstallExecuteResponse, UninstallOptions,
    UninstallPreviewResponse, UpdateLaunchResponse, VerifyRemoteResponse,
};
use crate::AppState;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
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
    let res_dir = state.resource_dir.clone();
    tokio::task::spawn_blocking(move || {
        let initialized = paths.is_initialized();
        let cli_version = resolve_huma_cli(res_dir.as_deref()).and_then(|p| probe_cli_version(&p));
        let (locale, saved_language) = resolve_effective_locale(&paths);
        let prefs = load_desktop_prefs(&paths);

        Ok(AppBootstrap {
            initialized,
            huma_home: paths.home.to_string_lossy().into_owned(),
            repo_dir: paths.repo_dir.to_string_lossy().into_owned(),
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            cli_version,
            platform: current_platform_name().to_string(),
            arch: current_arch_name().to_string(),
            locale,
            saved_language,
            close_to_tray: prefs.close_to_tray,
            onboarding_completed: prefs.onboarding_completed,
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
    let mut args = vec!["init".to_string()];
    if let Some(branch) = default_branch.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--branch".to_string());
        args.push(validate_git_ref_arg(branch, "defaultBranch")?);
    }
    if let Some(id) = device_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--device-id".to_string());
        args.push(validate_cli_value(id, "deviceId")?);
    }

    let val = run_huma_json(state.paths.clone(), state.resource_dir.clone(), args).await?;
    let already_initialized = val
        .get("alreadyInitialized")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let head_commit = val
        .get("headCommit")
        .and_then(Value::as_str)
        .map(ToString::to_string);

    let config = if let Some(name) = device_name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let patch = ConfigPatch {
            device_name: Some(name.to_string()),
            ..Default::default()
        };
        update_config_sync(&state.paths, &patch)?
    } else {
        load_config(&state.paths)
            .ok()
            .or_else(|| val.get("config").cloned())
            .unwrap_or_else(|| json!({}))
    };

    Ok(InitHumaResponse {
        already_initialized,
        config,
        head_commit,
    })
}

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
        is_clean: val
            .get("isClean")
            .and_then(Value::as_bool)
            .unwrap_or(true),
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

#[tauri::command]
pub async fn get_status(
    state: State<'_, AppState>,
    include_live: Option<bool>,
) -> IpcResult<StatusResponse> {
    if !state.paths.is_initialized() {
        return Err(IpcError::not_initialized(
            &state.paths.home.to_string_lossy(),
        ));
    }
    if include_live == Some(false) {
        let paths = state.paths.clone();
        let val = tokio::task::spawn_blocking(move || sessions::get_status_repo_fast_sync(&paths))
            .await
            .map_err(|e| IpcError::internal(format!("Fast get_status task failed: {e}")))??;
        return Ok(status_response_from_value(&state.paths, &val));
    }

    let args = vec!["status".to_string(), "--all".to_string()];
    let val = run_huma_json(state.paths.clone(), state.resource_dir.clone(), args).await?;
    Ok(status_response_from_value(&state.paths, &val))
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
    let updated_profile = patch.resource_profile.is_some();
    let paths = state.paths.clone();
    tokio::task::spawn_blocking(move || {
        let result = update_config_sync(&paths, &patch)?;
        if updated_profile {
            let status = get_daemon_status_sync(&paths);
            if status.running {
                if let Some(pid) = status.pid {
                    let profile = read_resource_profile(&paths);
                    apply_daemon_qos_for_pid(pid, profile, true);
                }
            }
        }
        Ok(result)
    })
    .await
    .map_err(|e| IpcError::internal(format!("Config update task failed: {e}")))?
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
    let paths = state.paths.clone();
    tokio::task::spawn_blocking(move || Ok(detect_harnesses_sync(&paths)))
        .await
        .map_err(|e| IpcError::internal(format!("Harness detect task failed: {e}")))?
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

#[tauri::command]
pub async fn setup_antigravity_skill(
    state: State<'_, AppState>,
    uninstall: Option<bool>,
) -> IpcResult<SetupAntigravityResponse> {
    let mut args = vec!["setup".to_string(), "antigravity".to_string()];
    if uninstall == Some(true) {
        args.push("--uninstall".to_string());
    }
    let val = run_huma_json(state.paths.clone(), state.resource_dir.clone(), args).await?;
    Ok(SetupAntigravityResponse {
        action: val
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("installed")
            .to_string(),
        skill_path: val
            .get("skillPath")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
    })
}

#[tauri::command]
pub async fn install_bundled_cli(
    state: State<'_, AppState>,
) -> IpcResult<InstallBundledCliResponse> {
    let res_dir = state.resource_dir.clone();
    tokio::task::spawn_blocking(move || install_bundled_cli_from_app(res_dir.as_deref(), None))
        .await
        .map_err(|e| IpcError::internal(format!("CLI install task failed: {e}")))?
}

// ---------------------------------------------------------------------------
// 3.2 Daemon & Autostart
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn get_daemon_status(state: State<'_, AppState>) -> IpcResult<DaemonStatusReport> {
    let paths = state.paths.clone();
    tokio::task::spawn_blocking(move || Ok(get_daemon_status_sync(&paths)))
        .await
        .map_err(|e| IpcError::internal(format!("Daemon status task failed: {e}")))?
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
    let report = start_daemon(
        &state.paths,
        state.resource_dir.clone(),
        interval_seconds,
        idle_seconds,
        remote_name,
        auto_push,
    )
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
    let res = stop_daemon(&state.paths, state.resource_dir.clone(), true).await?;
    let report = get_daemon_status_sync(&state.paths);
    let _ = app.emit("daemon:state-changed", &report);
    refresh_tray_menu(&app);
    Ok(res)
}

#[tauri::command]
pub async fn daemon_pause(
    app: AppHandle,
    state: State<'_, AppState>,
) -> IpcResult<DaemonControlResponse> {
    let res = pause_daemon(&state.paths, state.resource_dir.clone()).await?;
    let report = get_daemon_status_sync(&state.paths);
    let _ = app.emit("daemon:state-changed", &report);
    refresh_tray_menu(&app);
    Ok(res)
}

#[tauri::command]
pub async fn daemon_resume(
    app: AppHandle,
    state: State<'_, AppState>,
) -> IpcResult<DaemonControlResponse> {
    let res = resume_daemon(&state.paths, state.resource_dir.clone()).await?;
    let report = get_daemon_status_sync(&state.paths);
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
    emit_git_op(&app, "sync", true, None);
    let res = sync_now_daemon(
        &state.paths,
        state.resource_dir.clone(),
        remote_name,
        auto_push,
    )
    .await;
    emit_git_op(&app, "sync", false, None);
    let report = get_daemon_status_sync(&state.paths);
    let _ = app.emit("daemon:state-changed", &report);
    refresh_tray_menu(&app);
    res
}

#[tauri::command]
pub async fn get_daemon_logs(
    state: State<'_, AppState>,
    tail_lines: Option<usize>,
) -> IpcResult<DaemonLogsResponse> {
    let paths = state.paths.clone();
    let lines = tail_lines.unwrap_or(200);
    tokio::task::spawn_blocking(move || Ok(read_daemon_logs_sync(&paths, lines)))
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
// 3.3 Sessions & Checkout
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
        &state.paths,
        state.resource_dir.clone(),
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
    ref_name: Option<String>,
) -> IpcResult<SessionDetailResponse> {
    sessions::get_session_detail(&state.paths, project_fingerprint, session_slug, ref_name).await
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
        &state.paths,
        state.resource_dir.clone(),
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
    to: Option<String>,
    mode: Option<String>,
    force: Option<bool>,
    dry_run: Option<bool>,
    out_dir: Option<String>,
) -> IpcResult<Value> {
    emit_git_op(&app, "checkout", true, None);
    let res = sessions::checkout_session(
        &state.paths,
        state.resource_dir.clone(),
        target,
        project_fingerprint,
        session_slug,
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
// 3.4 Git GUI
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn git_list_refs(state: State<'_, AppState>) -> IpcResult<GitRefsResponse> {
    let paths = state.paths.clone();
    tokio::task::spawn_blocking(move || git::git_list_refs_sync(&paths))
        .await
        .map_err(|e| IpcError::internal(format!("git_list_refs task failed: {e}")))?
}

#[tauri::command]
pub async fn git_log(
    state: State<'_, AppState>,
    limit: Option<usize>,
    skip: Option<usize>,
    all: Option<bool>,
    ref_name: Option<String>,
    project_fingerprint: Option<String>,
    search: Option<String>,
) -> IpcResult<GitLogResponse> {
    let paths = state.paths.clone();
    let lim = limit.unwrap_or(50);
    let sk = skip.unwrap_or(0);
    let show_all = all.unwrap_or(ref_name.is_none());
    tokio::task::spawn_blocking(move || {
        git::git_log_sync(
            &paths,
            lim,
            sk,
            show_all,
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
    git::git_commit_detail(
        &state.paths,
        state.resource_dir.clone(),
        sha,
        include_semantic_diff.unwrap_or(true),
    )
    .await
}

#[tauri::command]
pub async fn git_diff(
    state: State<'_, AppState>,
    ref_a: Option<String>,
    ref_b: Option<String>,
    project_fingerprint: Option<String>,
    path_filter: Option<String>,
) -> IpcResult<Value> {
    git::git_diff(
        &state.paths,
        state.resource_dir.clone(),
        ref_a,
        ref_b,
        project_fingerprint,
        path_filter,
    )
    .await
}

#[tauri::command]
pub async fn git_switch_branch(state: State<'_, AppState>, name: String) -> IpcResult<Value> {
    git::git_switch_branch(&state.paths, state.resource_dir.clone(), name).await
}

#[tauri::command]
pub async fn git_create_branch(
    state: State<'_, AppState>,
    name: String,
    from_ref: Option<String>,
    checkout: Option<bool>,
) -> IpcResult<Value> {
    git::git_create_branch(
        &state.paths,
        state.resource_dir.clone(),
        name,
        from_ref,
        checkout.unwrap_or(false),
    )
    .await
}

#[tauri::command]
pub async fn git_delete_branch(
    state: State<'_, AppState>,
    name: String,
    force: Option<bool>,
) -> IpcResult<DeleteBranchResponse> {
    git::git_delete_branch(
        &state.paths,
        state.resource_dir.clone(),
        name,
        force.unwrap_or(false),
    )
    .await
}

#[tauri::command]
pub async fn git_create_checkpoint(
    state: State<'_, AppState>,
    name: Option<String>,
    message: Option<String>,
    project_fingerprint: Option<String>,
    session_slug: Option<String>,
) -> IpcResult<Value> {
    git::git_create_checkpoint(
        &state.paths,
        state.resource_dir.clone(),
        name,
        message,
        project_fingerprint,
        session_slug,
    )
    .await
}

#[tauri::command]
pub async fn git_merge(
    app: AppHandle,
    state: State<'_, AppState>,
    ref_name: String,
    message: Option<String>,
    dry_run: Option<bool>,
) -> IpcResult<Value> {
    emit_git_op(&app, "merge", true, None);
    let res = git::git_merge(
        &state.paths,
        state.resource_dir.clone(),
        ref_name,
        message,
        dry_run.unwrap_or(false),
    )
    .await;
    emit_git_op(&app, "merge", false, None);
    res
}

#[tauri::command]
pub async fn git_pull(
    app: AppHandle,
    state: State<'_, AppState>,
    remote_name: Option<String>,
    branch: Option<String>,
    auto_merge: Option<bool>,
) -> IpcResult<Value> {
    emit_git_op(&app, "pull", true, None);
    let res = git::git_pull(
        &state.paths,
        state.resource_dir.clone(),
        remote_name,
        branch,
        auto_merge,
    )
    .await;
    emit_git_op(&app, "pull", false, None);
    res
}

#[tauri::command]
pub async fn git_push(
    app: AppHandle,
    state: State<'_, AppState>,
    remote_name: Option<String>,
    branch: Option<String>,
    force: Option<bool>,
    auto_fork_on_diverge: Option<bool>,
) -> IpcResult<Value> {
    emit_git_op(&app, "push", true, None);
    let res = git::git_push(
        &state.paths,
        state.resource_dir.clone(),
        remote_name,
        branch,
        force.unwrap_or(false),
        auto_fork_on_diverge,
    )
    .await;
    emit_git_op(&app, "push", false, None);
    res
}

#[tauri::command]
pub async fn git_sync(
    app: AppHandle,
    state: State<'_, AppState>,
    remote_name: Option<String>,
    branch: Option<String>,
    commit_first: Option<bool>,
    auto_merge: Option<bool>,
    auto_fork_on_diverge: Option<bool>,
) -> IpcResult<Value> {
    emit_git_op(&app, "sync", true, None);
    let res = git::git_sync(
        &state.paths,
        state.resource_dir.clone(),
        remote_name,
        branch,
        commit_first,
        auto_merge,
        auto_fork_on_diverge,
    )
    .await;
    emit_git_op(&app, "sync", false, None);
    res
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
) -> IpcResult<ConfiguredRemote> {
    remotes::upsert_remote(
        &state.paths,
        state.resource_dir.clone(),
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
        },
    )
    .await
}

#[tauri::command]
pub async fn remove_remote(
    state: State<'_, AppState>,
    name: String,
) -> IpcResult<RemoveRemoteResponse> {
    remotes::remove_remote(&state.paths, state.resource_dir.clone(), name).await
}

#[tauri::command]
pub async fn set_default_remote(
    state: State<'_, AppState>,
    name: String,
) -> IpcResult<SetDefaultRemoteResponse> {
    let paths = state.paths.clone();
    tokio::task::spawn_blocking(move || remotes::set_default_remote_sync(&paths, &name))
        .await
        .map_err(|e| IpcError::internal(format!("set_default_remote task failed: {e}")))?
}

#[tauri::command]
pub async fn verify_remote(
    state: State<'_, AppState>,
    name: Option<String>,
) -> IpcResult<VerifyRemoteResponse> {
    remotes::verify_remote(&state.paths, state.resource_dir.clone(), name).await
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
    remotes::mount_cloudflare_oauth(
        &state.paths,
        state.resource_dir.clone(),
        bucket,
        prefix,
        remote_name,
        passphrase,
        relogin,
        pull_after,
        quota,
    )
    .await
}

#[tauri::command]
pub async fn mount_google_drive_oauth(
    state: State<'_, AppState>,
    input: MountGoogleDriveOauthInput,
) -> IpcResult<MountGoogleDriveOauthResponse> {
    remotes::mount_google_drive_oauth(&state.paths, state.resource_dir.clone(), input).await
}

#[tauri::command]
pub async fn get_remote_quota(
    state: State<'_, AppState>,
    remote_name: Option<String>,
) -> IpcResult<RemoteQuotaReport> {
    remotes::get_remote_quota(&state.paths, state.resource_dir.clone(), remote_name).await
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
        state.resource_dir.clone(),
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
pub async fn check_tool_availability(
    state: State<'_, AppState>,
) -> IpcResult<ToolAvailabilityResponse> {
    let res_dir = state.resource_dir.clone();
    tokio::task::spawn_blocking(move || Ok(check_tools_sync(res_dir.as_deref())))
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
            // Brief yield so IPC response reaches webview before process exits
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
        let resolved = picked.and_then(|fp| fp.into_path().ok()).map(|p| p.to_string_lossy().into_owned());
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
        return Err(IpcError::new("UNSUPPORTED", "Opening URLs is unsupported on this OS"));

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
        return Err(IpcError::new("UNSUPPORTED", "Reveal in file manager unsupported on this OS"));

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
    let raw_view = view?;
    let trimmed = raw_view.trim();
    if trimmed.is_empty() {
        return None;
    }
    let normalized_harness = harness
        .map(|h| h.trim().to_string())
        .filter(|h| !h.is_empty());
    let normalized_tab = tab
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty());
    Some(NavigateEvent {
        view: trimmed.to_string(),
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

#[tauri::command]
pub async fn quit_app(app: AppHandle, state: State<'_, AppState>) -> IpcResult<()> {
    state.explicit_quit.store(true, Ordering::SeqCst);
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
    // P2 #5: Keep `start_daemon: None` symmetric across desktop-prefs persistence and spawning.
    let want_daemon = start_daemon.unwrap_or(true);
    let paths_for_prefs = state.paths.clone();
    let saved_prefs = tokio::task::spawn_blocking(move || {
        persist_onboarding_completed(&paths_for_prefs, want_daemon)
    })
    .await
    .map_err(|e| IpcError::internal(format!("Onboarding persistence task failed: {e}")))??;

    let was_initialized = state.paths.is_initialized();
    if init_if_needed == Some(true) && !was_initialized {
        match run_huma_json(
            state.paths.clone(),
            state.resource_dir.clone(),
            vec!["init".to_string()],
        )
        .await
        {
            Ok(_) => {
                // Preserve any language chosen during onboarding Step 1 into the newly created config.json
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

    // P1 #4: Persist any unchecked/overridden harness enabled flags into config.json AFTER init
    // and STRICTLY BEFORE starting the background daemon so opted-out agents are never scanned.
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
        let current = get_daemon_status_sync(&state.paths);
        if current.running {
            daemon_started = true;
            let _ = app.emit("daemon:state-changed", &current);
        } else {
            match crate::daemon::start_daemon(
                &state.paths,
                state.resource_dir.clone(),
                None,
                None,
                None,
                None,
            )
            .await
            {
                Ok(report) => {
                    daemon_started = report.running;
                    let _ = app.emit("daemon:state-changed", &report);
                }
                Err(err) => {
                    eprintln!("warning: onboarding start_daemon failed: {err}");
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

    // Validate purge_data safety BEFORE stopping daemon or modifying autostart
    if opts.purge_data {
        uninstall::validate_huma_home_purge_target(&state.paths.home, &user_home)?;
    }

    let daemon_was_running = stop_daemon(&state.paths, state.resource_dir.clone(), true)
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
