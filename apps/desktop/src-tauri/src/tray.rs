use crate::config::{load_desktop_prefs, resolve_effective_locale};
use crate::types::{
    DaemonStatusReport, DesktopPrefs, GitOperationStatusEvent, NavigateEvent, UpdatePhase,
};
use crate::AppState;
use serde_json::Value;
use std::sync::atomic::Ordering;
use std::sync::OnceLock;
use std::time::Instant;
use tauri::image::Image;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager};

pub const TRAY_ID: &str = "huma-tray";
pub const POPOVER_WINDOW_LABEL: &str = "popover";
pub const POPOVER_LOGICAL_WIDTH: f64 = 448.0;
pub const POPOVER_LOGICAL_HEIGHT: f64 = 596.0;
pub const POPOVER_EDGE_MARGIN_LOGICAL: f64 = 8.0;
pub const POPOVER_TRAY_GAP_LOGICAL: f64 = 4.0;
pub const POPOVER_BLUR_DEBOUNCE_MS: u64 = 260;

static MONOTONIC_EPOCH: OnceLock<Instant> = OnceLock::new();

const ID_STATUS: &str = "tray-status";
const ID_OPEN: &str = "tray-open";
const ID_SYNC: &str = "tray-sync";
const ID_TOGGLE_PAUSE: &str = "tray-toggle-pause";
const ID_UPDATE: &str = "tray-update";
const ID_QUIT: &str = "tray-quit";

const TRAY_ICON_BYTES: &[u8] = include_bytes!("../icons/tray-icon@2x.png");

/// Monotonic process-lifetime clock in milliseconds (always `>= 1`, reserving `0` as "unset").
pub fn monotonic_now_ms() -> u64 {
    let epoch = MONOTONIC_EPOCH.get_or_init(Instant::now);
    let elapsed_ms = Instant::now()
        .saturating_duration_since(*epoch)
        .as_millis()
        .min(u128::from(u64::MAX - 1)) as u64;
    elapsed_ms.saturating_add(1)
}

/// Returns `true` when the popover was dismissed by focus loss less than
/// `POPOVER_BLUR_DEBOUNCE_MS` ago, preventing a tray-icon click that triggered
/// the blur from immediately reopening the popover.
pub fn should_suppress_reopen_after_blur(last_blur_ms: u64, now_ms: u64) -> bool {
    if last_blur_ms == 0 {
        return false;
    }
    let Some(elapsed) = now_ms.checked_sub(last_blur_ms) else {
        return false;
    };
    elapsed < POPOVER_BLUR_DEBOUNCE_MS
}

/// Returns `true` when focus loss should automatically dismiss the popover window.
/// Skips auto-hide whenever the user has pinned the popover via `set_popover_pinned(true)`.
pub fn should_hide_popover_on_blur(is_visible: bool, is_pinned: bool) -> bool {
    is_visible && !is_pinned
}

/// Compute the target top-left physical pixel position `(x, y)` for the tray popover
/// anchored to the tray icon rect and clamped cleanly within the monitor bounds.
///
/// All coordinates and dimensions (`tray_*`, `pop_*`, `mon_*`) are in physical pixels;
/// `scale_factor` scales the logical monitor edge margin (`8pt`) and non-macOS vertical gap (`4pt`).
/// On macOS (`is_macos == true`), docks FLUSH against the bottom edge of the menu bar
/// (`gap = 0.0`, `min_y = mon_y`) so the concave top shoulder curves melt directly into the bar.
#[allow(clippy::too_many_arguments)]
pub fn compute_popover_position(
    tray_x: f64,
    tray_y: f64,
    tray_w: f64,
    tray_h: f64,
    pop_w: f64,
    pop_h: f64,
    mon_x: f64,
    mon_y: f64,
    mon_w: f64,
    mon_h: f64,
    scale_factor: f64,
    is_macos: bool,
) -> (i32, i32) {
    let scale = if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor
    } else {
        1.0
    };
    let margin = POPOVER_EDGE_MARGIN_LOGICAL * scale;
    let gap = if is_macos {
        0.0
    } else {
        POPOVER_TRAY_GAP_LOGICAL * scale
    };

    // Horizontally center popover on the tray icon, clamped to monitor bounds with margin.
    let raw_x = tray_x + tray_w / 2.0 - pop_w / 2.0;
    let min_x = mon_x + margin;
    let max_x = (mon_x + mon_w - pop_w - margin).max(min_x);
    let x = raw_x.clamp(min_x, max_x);

    // Vertically dock FLUSH below the macOS menu bar (`gap = 0.0`, `min_y = mon_y`) so the
    // concave top ear fillets sit seamlessly against the menu bar; on Linux/Windows anchor
    // below or above the taskbar with `POPOVER_TRAY_GAP_LOGICAL`.
    let tray_center_y = tray_y + tray_h / 2.0;
    let place_below = is_macos || tray_center_y < mon_y + mon_h / 2.0;
    let raw_y = if place_below {
        tray_y + tray_h + gap
    } else {
        tray_y - pop_h - gap
    };
    let min_y = if is_macos { mon_y } else { mon_y + margin };
    let max_y = (mon_y + mon_h - pop_h - margin).max(min_y);
    let y = raw_y.clamp(min_y, max_y);

    (x.round() as i32, y.round() as i32)
}

pub fn hide_popover_window(app: &AppHandle) {
    if let Some(popover) = app.get_webview_window(POPOVER_WINDOW_LABEL) {
        if popover.is_visible().unwrap_or(true) {
            let _ = popover.hide();
        }
    }
}

pub fn show_main_window(app: &AppHandle) {
    hide_popover_window(app);
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

pub fn emit_navigate_main(app: &AppHandle, payload: &NavigateEvent) {
    let _ = app.emit_to("main", "huma:navigate", payload);
    let _ = app.emit_to("main", "nav:navigate", payload);
}

/// Extracts physical tray icon bounds `(x, y, width, height)` when `rect` has positive
/// dimensions; returns `None` for zero-sized/degenerate rects (such as `Rect::default()`
/// on platforms that don't report tray geometry) so callers fall back to monitor-corner anchoring.
pub fn extract_usable_tray_rect_physical(
    rect: &tauri::Rect,
    scale_factor: f64,
) -> Option<(f64, f64, f64, f64)> {
    let valid_scale = if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor
    } else {
        1.0
    };
    let pos = rect.position.to_physical::<f64>(valid_scale);
    let sz = rect.size.to_physical::<f64>(valid_scale);
    if !pos.x.is_finite()
        || !pos.y.is_finite()
        || !sz.width.is_finite()
        || !sz.height.is_finite()
        || (sz.width <= 0.0 && sz.height <= 0.0)
    {
        return None;
    }
    Some((pos.x, pos.y, sz.width.max(0.0), sz.height.max(0.0)))
}

fn select_monitor_for_tray(
    app: &AppHandle,
    popover: &tauri::WebviewWindow,
    tray_rect: Option<&tauri::Rect>,
) -> Option<tauri::Monitor> {
    if let Some(rect) = tray_rect {
        if let Ok(monitors) = app.available_monitors() {
            for mon in &monitors {
                let Some((rx, ry, rw, rh)) =
                    extract_usable_tray_rect_physical(rect, mon.scale_factor())
                else {
                    break;
                };
                let cx = rx + rw / 2.0;
                let cy = ry + rh / 2.0;

                let mx = f64::from(mon.position().x);
                let my = f64::from(mon.position().y);
                let mw = f64::from(mon.size().width);
                let mh = f64::from(mon.size().height);

                if cx >= mx && cx <= mx + mw && cy >= my && cy <= my + mh {
                    return Some(mon.clone());
                }
            }
        }
    }

    app.primary_monitor()
        .ok()
        .flatten()
        .or_else(|| popover.current_monitor().ok().flatten())
}

pub fn toggle_tray_popover(app: &AppHandle, tray_rect: Option<tauri::Rect>) {
    let Some(popover) = app.get_webview_window(POPOVER_WINDOW_LABEL) else {
        show_main_window(app);
        return;
    };

    if popover.is_visible().unwrap_or(false) {
        let _ = popover.hide();
        return;
    }

    let state = app.state::<AppState>();
    let last_blur = state.popover_last_blur_ms.load(Ordering::SeqCst);
    if should_suppress_reopen_after_blur(last_blur, monotonic_now_ms()) {
        return;
    }

    let is_macos = cfg!(target_os = "macos");

    if let Some(monitor) = select_monitor_for_tray(app, &popover, tray_rect.as_ref()) {
        let scale = monitor.scale_factor();
        let valid_scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };

        let (pop_w, pop_h) = match (popover.outer_size(), popover.scale_factor()) {
            (Ok(sz), Ok(cur_scale))
                if sz.width > 0 && sz.height > 0 && cur_scale.is_finite() && cur_scale > 0.0 =>
            {
                let logical_w = f64::from(sz.width) / cur_scale;
                let logical_h = f64::from(sz.height) / cur_scale;
                (logical_w * valid_scale, logical_h * valid_scale)
            }
            _ => (
                POPOVER_LOGICAL_WIDTH * valid_scale,
                POPOVER_LOGICAL_HEIGHT * valid_scale,
            ),
        };

        let mon_x = f64::from(monitor.position().x);
        let mon_y = f64::from(monitor.position().y);
        let mon_w = f64::from(monitor.size().width);
        let mon_h = f64::from(monitor.size().height);

        let fallback_tray = if is_macos {
            (
                mon_x + mon_w - 40.0 * valid_scale,
                mon_y,
                24.0 * valid_scale,
                24.0 * valid_scale,
            )
        } else {
            (
                mon_x + mon_w - 40.0 * valid_scale,
                mon_y + mon_h - 40.0 * valid_scale,
                24.0 * valid_scale,
                40.0 * valid_scale,
            )
        };
        let (tray_x, tray_y, tray_w, tray_h) = tray_rect
            .as_ref()
            .and_then(|rect| extract_usable_tray_rect_physical(rect, valid_scale))
            .unwrap_or(fallback_tray);

        let (x, y) = compute_popover_position(
            tray_x,
            tray_y,
            tray_w,
            tray_h,
            pop_w,
            pop_h,
            mon_x,
            mon_y,
            mon_w,
            mon_h,
            valid_scale,
            is_macos,
        );

        let _ = popover.set_position(tauri::Position::Physical(tauri::PhysicalPosition::new(
            x, y,
        )));
    }

    #[cfg(target_os = "macos")]
    {
        let _ = popover.set_visible_on_all_workspaces(true);
    }
    let _ = popover.set_always_on_top(true);
    let _ = popover.show();
    let _ = popover.set_focus();
    let _ = app.emit_to(POPOVER_WINDOW_LABEL, "popover:shown", ());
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
        let daemon_report = state.sync_service.status().await;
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
    let daemon_report = state.sync_service.status_blocking();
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
                rect,
                ..
            } = event
            {
                toggle_tray_popover(tray.app_handle(), Some(rect));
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
                        let _ = state.sync_service.sync_now(None, None).await;
                        let _ = app_handle.emit(
                            "git:operation-status",
                            GitOperationStatusEvent {
                                op: "sync".to_string(),
                                running: false,
                                message: None,
                            },
                        );
                        let report = state.sync_service.status().await;
                        let _ = app_handle.emit("daemon:state-changed", &report);
                        refresh_tray_menu(&app_handle);
                    });
                }
                ID_TOGGLE_PAUSE => {
                    tauri::async_runtime::spawn(async move {
                        let state = app_handle.state::<AppState>();
                        let status = state.sync_service.status().await;
                        let is_paused = status
                            .state
                            .as_ref()
                            .and_then(|s| s.get("paused"))
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        if is_paused {
                            let _ = state.sync_service.resume().await;
                        } else {
                            let _ = state.sync_service.pause().await;
                        }
                        let report = state.sync_service.status().await;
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
                            emit_navigate_main(
                                &app_handle,
                                &NavigateEvent {
                                    view: "settings".to_string(),
                                    tab: Some("updates".to_string()),
                                    open_update_modal: Some(true),
                                    harness: None,
                                },
                            );
                        } else {
                            emit_navigate_main(
                                &app_handle,
                                &NavigateEvent {
                                    view: "settings".to_string(),
                                    tab: Some("updates".to_string()),
                                    open_update_modal: Some(false),
                                    harness: None,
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
                                    emit_navigate_main(
                                        &app_handle,
                                        &NavigateEvent {
                                            view: "settings".to_string(),
                                            tab: Some("updates".to_string()),
                                            open_update_modal: Some(true),
                                            harness: None,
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
                        // Gracefully stop & flush in-process SyncService before exit
                        let _ = state.sync_service.stop(false).await;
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
