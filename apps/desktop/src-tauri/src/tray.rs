use crate::config::{load_desktop_prefs, resolve_effective_locale};
use crate::daemon::{get_daemon_status_sync, pause_daemon, resume_daemon, sync_now_daemon};
use crate::types::{
    DaemonStatusReport, DesktopPrefs, GitOperationStatusEvent, NavigateEvent, UpdatePhase,
};
use crate::AppState;
use serde_json::Value;
use std::sync::atomic::Ordering;
use tauri::image::Image;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager};

pub const TRAY_ID: &str = "huma-tray";

const ID_STATUS: &str = "tray-status";
const ID_OPEN: &str = "tray-open";
const ID_SYNC: &str = "tray-sync";
const ID_TOGGLE_PAUSE: &str = "tray-toggle-pause";
const ID_UPDATE: &str = "tray-update";
const ID_QUIT: &str = "tray-quit";

const TRAY_ICON_BYTES: &[u8] = include_bytes!("../icons/tray-icon@2x.png");

pub fn show_main_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

fn format_daemon_status_label(report: &DaemonStatusReport, is_zh: bool) -> String {
    if !report.running {
        return if is_zh {
            "后台同步：已停止".to_string()
        } else {
            "Daemon: Stopped".to_string()
        };
    }
    let phase = report
        .state
        .as_ref()
        .and_then(|s| s.get("phase"))
        .and_then(Value::as_str)
        .unwrap_or("idle");
    let paused = report
        .state
        .as_ref()
        .and_then(|s| s.get("paused"))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    if paused || phase == "paused" {
        return if is_zh {
            "后台同步：已暂停".to_string()
        } else {
            "Daemon: Paused".to_string()
        };
    }

    match phase {
        "uploading" => {
            if is_zh {
                "后台同步：正在上传…".to_string()
            } else {
                "Daemon: Uploading…".to_string()
            }
        }
        "snapshotting" => {
            if is_zh {
                "后台同步：正在快照…".to_string()
            } else {
                "Daemon: Snapshotting…".to_string()
            }
        }
        "error" => {
            if is_zh {
                "后台同步：同步异常".to_string()
            } else {
                "Daemon: Sync Error".to_string()
            }
        }
        _ => {
            if is_zh {
                "后台同步：运行中".to_string()
            } else {
                "Daemon: Running".to_string()
            }
        }
    }
}

/// System tray `Sync Now` is enabled ONLY after onboarding has completed AND Huma is initialized,
/// preventing accidental pre-onboarding scans or syncs from the menu bar.
pub fn is_tray_sync_enabled(prefs: &DesktopPrefs, initialized: bool) -> bool {
    prefs.onboarding_completed && initialized
}

fn build_tray_menu_inner(
    app: &AppHandle,
    daemon_report: &DaemonStatusReport,
    update_phase: UpdatePhase,
    latest_version: Option<&str>,
    is_zh: bool,
    sync_enabled: bool,
) -> tauri::Result<Menu<tauri::Wry>> {
    let status_label = format_daemon_status_label(daemon_report, is_zh);
    let is_paused = daemon_report
        .state
        .as_ref()
        .and_then(|s| s.get("paused"))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let open_label = if is_zh { "打开 Huma" } else { "Open Huma" };
    let sync_label = if is_zh { "立即同步" } else { "Sync Now" };
    let pause_label = match (is_paused, is_zh) {
        (true, true) => "恢复自动同步",
        (true, false) => "Resume Auto-Sync",
        (false, true) => "暂停自动同步",
        (false, false) => "Pause Auto-Sync",
    };
    let update_label = match (update_phase, latest_version) {
        (UpdatePhase::ReadyToRestart, Some(ver)) => {
            if is_zh {
                format!("重启以更新至 v{ver}")
            } else {
                format!("Restart to Update to v{ver}")
            }
        }
        (UpdatePhase::Available, Some(ver)) => {
            if is_zh {
                format!("新版本可用：v{ver}…")
            } else {
                format!("Update Available: v{ver}…")
            }
        }
        _ => {
            if is_zh {
                "检查更新…".to_string()
            } else {
                "Check for Updates…".to_string()
            }
        }
    };
    let quit_label = if is_zh { "退出 Huma" } else { "Quit Huma" };

    let status_item = MenuItem::with_id(app, ID_STATUS, &status_label, false, None::<&str>)?;
    let open_item = MenuItem::with_id(app, ID_OPEN, open_label, true, None::<&str>)?;
    let sync_item = MenuItem::with_id(app, ID_SYNC, sync_label, sync_enabled, None::<&str>)?;
    let pause_item = MenuItem::with_id(app, ID_TOGGLE_PAUSE, pause_label, true, None::<&str>)?;
    let sep1 = PredefinedMenuItem::separator(app)?;
    let update_item = MenuItem::with_id(app, ID_UPDATE, &update_label, true, None::<&str>)?;
    let sep2 = PredefinedMenuItem::separator(app)?;
    let quit_item = MenuItem::with_id(app, ID_QUIT, quit_label, true, None::<&str>)?;

    Menu::with_items(
        app,
        &[
            &status_item,
            &open_item,
            &sync_item,
            &pause_item,
            &sep1,
            &update_item,
            &sep2,
            &quit_item,
        ],
    )
}

pub fn refresh_tray_menu(app: &AppHandle) {
    let app_clone = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = app_clone.state::<AppState>();
        let (locale, _) = resolve_effective_locale(&state.paths);
        let is_zh = locale.eq_ignore_ascii_case("zh-cn");
        let daemon_report = get_daemon_status_sync(&state.paths);
        let update_state = state.updater.get_state().await;
        let prefs = load_desktop_prefs(&state.paths);
        let sync_enabled = is_tray_sync_enabled(&prefs, state.paths.is_initialized());

        if let Some(tray) = app_clone.tray_by_id(TRAY_ID) {
            if let Ok(menu) = build_tray_menu_inner(
                &app_clone,
                &daemon_report,
                update_state.phase,
                update_state.latest_version.as_deref(),
                is_zh,
                sync_enabled,
            ) {
                let _ = tray.set_menu(Some(menu));
            }
        }
    });
}

pub fn setup_tray(app: &AppHandle) -> tauri::Result<()> {
    let state = app.state::<AppState>();
    let (locale, _) = resolve_effective_locale(&state.paths);
    let is_zh = locale.eq_ignore_ascii_case("zh-cn");
    let daemon_report = get_daemon_status_sync(&state.paths);
    let prefs = load_desktop_prefs(&state.paths);
    let sync_enabled = is_tray_sync_enabled(&prefs, state.paths.is_initialized());
    let menu = build_tray_menu_inner(
        app,
        &daemon_report,
        UpdatePhase::Idle,
        None,
        is_zh,
        sync_enabled,
    )?;

    let icon = Image::from_bytes(TRAY_ICON_BYTES)?;

    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .menu(&menu)
        .tooltip("Huma")
        .show_menu_on_left_click(false);

    #[cfg(target_os = "macos")]
    {
        builder = builder.icon_templated(icon);
    }
    #[cfg(not(target_os = "macos"))]
    {
        builder = builder.icon(icon);
    }

    builder
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main_window(tray.app_handle());
            }
        })
        .on_menu_event(|app, event| {
            let id = event.id().as_ref().to_string();
            let app_handle = app.clone();
            match id.as_str() {
                ID_OPEN => {
                    show_main_window(&app_handle);
                }
                ID_SYNC => {
                    tauri::async_runtime::spawn(async move {
                        let state = app_handle.state::<AppState>();
                        let prefs = load_desktop_prefs(&state.paths);
                        if !is_tray_sync_enabled(&prefs, state.paths.is_initialized()) {
                            show_main_window(&app_handle);
                            refresh_tray_menu(&app_handle);
                            return;
                        }
                        let _ = app_handle.emit(
                            "git:operation-status",
                            GitOperationStatusEvent {
                                op: "sync".to_string(),
                                running: true,
                                message: None,
                            },
                        );
                        let _ = sync_now_daemon(
                            &state.paths,
                            state.resource_dir.clone(),
                            None,
                            None,
                        )
                        .await;
                        let _ = app_handle.emit(
                            "git:operation-status",
                            GitOperationStatusEvent {
                                op: "sync".to_string(),
                                running: false,
                                message: None,
                            },
                        );
                        let report = get_daemon_status_sync(&state.paths);
                        let _ = app_handle.emit("daemon:state-changed", &report);
                        refresh_tray_menu(&app_handle);
                    });
                }
                ID_TOGGLE_PAUSE => {
                    tauri::async_runtime::spawn(async move {
                        let state = app_handle.state::<AppState>();
                        let status = get_daemon_status_sync(&state.paths);
                        let is_paused = status
                            .state
                            .as_ref()
                            .and_then(|s| s.get("paused"))
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        if is_paused {
                            let _ = resume_daemon(&state.paths, state.resource_dir.clone()).await;
                        } else {
                            let _ = pause_daemon(&state.paths, state.resource_dir.clone()).await;
                        }
                        let report = get_daemon_status_sync(&state.paths);
                        let _ = app_handle.emit("daemon:state-changed", &report);
                        refresh_tray_menu(&app_handle);
                    });
                }
                ID_UPDATE => {
                    tauri::async_runtime::spawn(async move {
                        let state = app_handle.state::<AppState>();
                        let ustate = state.updater.get_state().await;
                        if ustate.phase == UpdatePhase::ReadyToRestart
                            && state.updater.apply_staged_update(true).await.unwrap_or(false)
                        {
                            state.explicit_quit.store(true, Ordering::SeqCst);
                            app_handle.exit(0);
                            return;
                        }

                        show_main_window(&app_handle);
                        if ustate.phase == UpdatePhase::Available {
                            let _ = app_handle.emit(
                                "nav:navigate",
                                NavigateEvent {
                                    view: "settings".to_string(),
                                    tab: Some("updates".to_string()),
                                    open_update_modal: Some(true),
                                },
                            );
                        } else {
                            let _ = app_handle.emit(
                                "nav:navigate",
                                NavigateEvent {
                                    view: "settings".to_string(),
                                    tab: Some("updates".to_string()),
                                    open_update_modal: Some(false),
                                },
                            );
                            let app_for_emit = app_handle.clone();
                            let checked = state
                                .updater
                                .check_for_updates(true, move |st| {
                                    let _ = app_for_emit.emit("update:state-changed", st);
                                })
                                .await;
                            if let Ok(st) = checked {
                                if st.phase == UpdatePhase::Available {
                                    let _ = app_handle.emit(
                                        "nav:navigate",
                                        NavigateEvent {
                                            view: "settings".to_string(),
                                            tab: Some("updates".to_string()),
                                            open_update_modal: Some(true),
                                        },
                                    );
                                }
                            }
                            refresh_tray_menu(&app_handle);
                        }
                    });
                }
                ID_QUIT => {
                    tauri::async_runtime::spawn(async move {
                        let state = app_handle.state::<AppState>();
                        state.explicit_quit.store(true, Ordering::SeqCst);
                        // Magpie pattern: if verified update is staged, apply silently on quit
                        if state.updater.has_staged_update().await {
                            let _ = state.updater.apply_staged_update(false).await;
                        }
                        app_handle.exit(0);
                    });
                }
                _ => {}
            }
        })
        .build(app)?;

    Ok(())
}
