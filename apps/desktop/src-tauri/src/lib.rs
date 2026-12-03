pub mod cli;
pub mod commands;
pub mod config;
pub mod daemon;
pub mod error;
pub mod git;
pub mod paths;
pub mod permissions;
pub mod remotes;
pub mod sessions;
pub mod tray;
pub mod types;
pub mod uninstall;
pub mod updater;

#[cfg(test)]
mod tests;

use crate::config::load_desktop_prefs;
use crate::daemon::{get_daemon_status_sync, start_daemon};
use crate::paths::HumaPaths;
use crate::permissions::should_auto_start_daemon;
use crate::tray::{
    monotonic_now_ms, refresh_tray_menu, setup_tray, show_main_window, POPOVER_WINDOW_LABEL,
};
use crate::types::UpdatePhase;
use crate::updater::{cleanup_retired_bundles_on_boot, UpdatePreferences, UpdaterManager};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tauri::{Emitter, Manager, RunEvent, WindowEvent};
use tauri_plugin_autostart::MacosLauncher;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowCloseAction {
    PreventAndHide,
    AllowClose,
    QuitApp,
}

/// Pure close-event policy ensuring `popover` hides on user close while never blocking
/// full application exit when `main` closes with `close_to_tray == false`.
pub fn decide_window_close_action(
    window_label: &str,
    close_to_tray: bool,
    explicit_quit: bool,
) -> WindowCloseAction {
    if window_label == POPOVER_WINDOW_LABEL {
        if explicit_quit {
            WindowCloseAction::AllowClose
        } else {
            WindowCloseAction::PreventAndHide
        }
    } else if !explicit_quit && close_to_tray {
        WindowCloseAction::PreventAndHide
    } else {
        WindowCloseAction::QuitApp
    }
}

pub struct AppState {
    pub paths: HumaPaths,
    pub resource_dir: Option<PathBuf>,
    pub updater: Arc<UpdaterManager>,
    pub explicit_quit: Arc<AtomicBool>,
    pub close_to_tray: Arc<AtomicBool>,
    pub popover_last_blur_ms: Arc<AtomicU64>,
}

fn spawn_daemon_monitor(app: tauri::AppHandle) {
    tauri::async_runtime::spawn(async move {
        let mut last_fingerprint = String::new();
        let mut interval = tokio::time::interval(Duration::from_secs(2));
        loop {
            interval.tick().await;
            let state = app.state::<AppState>();
            let paths = state.paths.clone();
            let report = tokio::task::spawn_blocking(move || get_daemon_status_sync(&paths))
                .await
                .ok();

            if let Some(report) = report {
                let fp = serde_json::to_string(&report).unwrap_or_default();
                if fp != last_fingerprint {
                    last_fingerprint = fp;
                    let _ = app.emit("daemon:state-changed", &report);
                    refresh_tray_menu(&app);
                }
            }
        }
    });
}

fn spawn_update_scheduler(app: tauri::AppHandle) {
    tauri::async_runtime::spawn(async move {
        // Initial delayed check shortly after app launch
        tokio::time::sleep(Duration::from_secs(12)).await;

        loop {
            let state = app.state::<AppState>();
            let prefs = UpdatePreferences::load(&state.paths);
            let interval_hours = prefs.check_interval_hours.clamp(1, 24);

            if prefs.auto_check {
                let app_emit = app.clone();
                if let Ok(checked) = state
                    .updater
                    .check_for_updates(false, move |st| {
                        let _ = app_emit.emit("update:state-changed", st);
                    })
                    .await
                {
                    refresh_tray_menu(&app);

                    // Auto-download in background when enabled, eligible, and not snoozed/skipped
                    if checked.phase == UpdatePhase::Available
                        && checked.can_self_update
                        && prefs.auto_download
                        && !prefs.is_snoozed()
                        && checked
                            .latest_version
                            .as_deref()
                            .is_some_and(|v| !prefs.is_version_skipped(v))
                    {
                        let app_dl_emit = app.clone();
                        let _ = state
                            .updater
                            .download_and_stage(move |st| {
                                let _ = app_dl_emit.emit("update:state-changed", st);
                            })
                            .await;
                        refresh_tray_menu(&app);
                    }
                }
            }

            tokio::time::sleep(Duration::from_secs(interval_hours * 3600)).await;
        }
    });
}

pub fn run() {
    let paths = HumaPaths::resolve();
    let prefs = load_desktop_prefs(&paths);
    let explicit_quit = Arc::new(AtomicBool::new(false));
    let close_to_tray = Arc::new(AtomicBool::new(prefs.close_to_tray));
    let popover_last_blur_ms = Arc::new(AtomicU64::new(0));

    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            show_main_window(app);
        }))
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            Some(vec![]),
        ))
        .plugin(tauri_plugin_dialog::init())
        .setup(move |app| {
            // 1. Clean retired macOS update bundles from prior atomic swaps
            std::thread::spawn(|| {
                let _ = cleanup_retired_bundles_on_boot();
            });

            let resource_dir = app.path().resource_dir().ok();
            let updater = Arc::new(UpdaterManager::new(
                paths.clone(),
                resource_dir.clone(),
                env!("CARGO_PKG_VERSION").to_string(),
            ));

            app.manage(AppState {
                paths: paths.clone(),
                resource_dir: resource_dir.clone(),
                updater,
                explicit_quit: explicit_quit.clone(),
                close_to_tray: close_to_tray.clone(),
                popover_last_blur_ms: popover_last_blur_ms.clone(),
            });

            // 2. Setup adaptive system tray icon & menu
            if let Err(err) = setup_tray(app.handle()) {
                eprintln!("warning: failed to initialize system tray: {err}");
            }

            // 3. Auto-start daemon on app launch ONLY after onboarding is completed,
            //    Huma is initialized, and the user has not explicitly stopped it.
            let app_for_daemon = app.handle().clone();
            let paths_for_daemon = paths.clone();
            let res_for_daemon = resource_dir.clone();
            let prefs_for_daemon = prefs.clone();
            tauri::async_runtime::spawn(async move {
                if should_auto_start_daemon(&prefs_for_daemon, paths_for_daemon.is_initialized()) {
                    let current = get_daemon_status_sync(&paths_for_daemon);
                    if !current.running {
                        let _ = start_daemon(
                            &paths_for_daemon,
                            res_for_daemon,
                            None,
                            None,
                            None,
                            None,
                        )
                        .await;
                        let updated = get_daemon_status_sync(&paths_for_daemon);
                        let _ = app_for_daemon.emit("daemon:state-changed", &updated);
                        refresh_tray_menu(&app_for_daemon);
                    }
                }
            });

            // 4. Start background daemon watcher & periodic update scheduler
            spawn_daemon_monitor(app.handle().clone());
            spawn_update_scheduler(app.handle().clone());

            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() == POPOVER_WINDOW_LABEL {
                match event {
                    WindowEvent::Focused(false) => {
                        if window.is_visible().unwrap_or(true) {
                            let state = window.app_handle().state::<AppState>();
                            state
                                .popover_last_blur_ms
                                .store(monotonic_now_ms(), Ordering::SeqCst);
                            let _ = window.hide();
                        }
                    }
                    WindowEvent::CloseRequested { api, .. } => {
                        let state = window.app_handle().state::<AppState>();
                        let action = decide_window_close_action(
                            window.label(),
                            state.close_to_tray.load(Ordering::SeqCst),
                            state.explicit_quit.load(Ordering::SeqCst),
                        );
                        if action == WindowCloseAction::PreventAndHide {
                            api.prevent_close();
                            let _ = window.hide();
                        }
                    }
                    _ => {}
                }
                return;
            }

            if let WindowEvent::CloseRequested { api, .. } = event {
                let app = window.app_handle();
                let state = app.state::<AppState>();
                let action = decide_window_close_action(
                    window.label(),
                    state.close_to_tray.load(Ordering::SeqCst),
                    state.explicit_quit.load(Ordering::SeqCst),
                );
                match action {
                    WindowCloseAction::PreventAndHide => {
                        api.prevent_close();
                        #[cfg(target_os = "macos")]
                        {
                            if window.is_fullscreen().unwrap_or(false) {
                                let _ = window.set_fullscreen(false);
                            }
                        }
                        let _ = window.hide();
                    }
                    WindowCloseAction::QuitApp => {
                        // Closing `main` with `close_to_tray == false` must quit cleanly
                        // rather than leaving the hidden `popover` window stranded as a zombie.
                        api.prevent_close();
                        let already_quitting = state.explicit_quit.swap(true, Ordering::SeqCst);
                        if !already_quitting {
                            let app_handle = app.clone();
                            tauri::async_runtime::spawn(async move {
                                let st = app_handle.state::<AppState>();
                                if st.updater.has_staged_update().await {
                                    let _ = st.updater.apply_staged_update(false).await;
                                }
                                app_handle.exit(0);
                            });
                        }
                    }
                    WindowCloseAction::AllowClose => {}
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            // App, Config & Harnesses
            commands::get_app_bootstrap,
            commands::init_huma,
            commands::get_status,
            commands::get_config,
            commands::update_config,
            commands::set_language,
            commands::detect_harnesses,
            commands::set_harness_enabled,
            commands::setup_antigravity_skill,
            commands::install_bundled_cli,
            // Daemon & Autostart
            commands::get_daemon_status,
            commands::daemon_start,
            commands::daemon_stop,
            commands::daemon_pause,
            commands::daemon_resume,
            commands::daemon_sync_now,
            commands::get_daemon_logs,
            commands::get_autostart_status,
            commands::set_app_autostart,
            // Sessions & Checkout
            commands::list_sessions,
            commands::get_session_detail,
            commands::snapshot_now,
            commands::checkout_session,
            // Git GUI
            commands::git_list_refs,
            commands::git_log,
            commands::git_commit_detail,
            commands::git_diff,
            commands::git_switch_branch,
            commands::git_create_branch,
            commands::git_delete_branch,
            commands::git_create_checkpoint,
            commands::git_merge,
            commands::git_pull,
            commands::git_push,
            commands::git_sync,
            // Remotes / Upload Destinations
            commands::list_remotes,
            commands::upsert_remote,
            commands::remove_remote,
            commands::set_default_remote,
            commands::verify_remote,
            commands::clear_remote_credentials,
            commands::mount_cloudflare_oauth,
            commands::mount_google_drive_oauth,
            commands::get_remote_quota,
            commands::set_remote_quota,
            commands::rotate_remote,
            commands::check_tool_availability,
            // Updates
            commands::update_get_state,
            commands::update_check,
            commands::update_download,
            commands::update_cancel,
            commands::update_install_and_restart,
            commands::update_snooze,
            commands::update_skip_version,
            // System Utilities
            commands::pick_directory,
            commands::open_external_url,
            commands::reveal_in_file_manager,
            // Popover & Window Handoff
            commands::open_main_window,
            commands::hide_popover,
            commands::quit_app,
            // Permissions & Onboarding
            commands::get_permissions_status,
            commands::open_system_permission_settings,
            commands::complete_onboarding,
            commands::reset_onboarding,
            // Self-Uninstall
            commands::preview_uninstall,
            commands::execute_uninstall,
        ]);

    let app = builder
        .build(tauri::generate_context!())
        .expect("error while building Huma Desktop");

    app.run(|app_handle, event| {
        #[cfg(target_os = "macos")]
        if let RunEvent::Reopen {
            has_visible_windows,
            ..
        } = event
        {
            if !has_visible_windows {
                show_main_window(app_handle);
            }
        }
        #[cfg(not(target_os = "macos"))]
        let _ = (app_handle, event);
    });
}
