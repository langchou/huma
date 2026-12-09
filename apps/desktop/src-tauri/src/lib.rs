pub mod commands;
pub mod config;
pub mod engine;
pub mod error;
pub mod paths;
pub mod permissions;
pub mod remotes;
pub mod sessions;
pub mod sync_service;
pub mod tailscale;
pub mod tray;
pub mod types;
pub mod uninstall;
pub mod updater;

use crate::config::load_desktop_prefs;
use crate::engine::V2Engine;
use crate::paths::HumaPaths;
use crate::permissions::should_auto_start_daemon;
use crate::sync_service::SyncService;
use crate::tailscale::TailscaleService;
use crate::tray::{
    monotonic_now_ms, refresh_tray_menu, setup_tray, should_hide_popover_on_blur,
    show_main_window, POPOVER_WINDOW_LABEL,
};
use crate::types::UpdatePhase;
use crate::updater::{
    cleanup_retired_bundles_on_boot, ensure_macos_bundle_icon_cache_fresh, UpdatePreferences,
    UpdaterManager,
};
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
    pub engine: Arc<V2Engine>,
    pub sync_service: Arc<SyncService>,
    pub tailscale: Arc<TailscaleService>,
    pub updater: Arc<UpdaterManager>,
    pub explicit_quit: Arc<AtomicBool>,
    pub close_to_tray: Arc<AtomicBool>,
    pub popover_last_blur_ms: Arc<AtomicU64>,
    pub popover_pinned: Arc<AtomicBool>,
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

#[cfg(target_os = "macos")]
fn apply_macos_runtime_dock_icon(resource_dir: Option<&std::path::Path>) {
    use objc2::{AnyThread, MainThreadMarker};
    use objc2_app_kit::{NSApplication, NSImage};
    use objc2_foundation::NSData;

    const FALLBACK_DOCK_ICON_PNG: &[u8] = include_bytes!("../icons/icon.png");

    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };

    // Load bundled Contents/Resources/icon.icns first (Retina macOS artwork), falling back
    // to the embedded white-background / black-Huma PNG in dev builds.
    let bundled_bytes = resource_dir
        .map(|dir| dir.join("icon.icns"))
        .or_else(|| {
            crate::updater::resolve_current_macos_app_bundle()
                .ok()
                .map(|bundle| bundle.join("Contents").join("Resources").join("icon.icns"))
        })
        .and_then(|path| {
            let meta = std::fs::symlink_metadata(&path).ok()?;
            if !meta.file_type().is_file() || meta.file_type().is_symlink() {
                return None;
            }
            std::fs::read(&path).ok().filter(|bytes| !bytes.is_empty())
        });

    let icon_bytes: &[u8] = bundled_bytes.as_deref().unwrap_or(FALLBACK_DOCK_ICON_PNG);
    let data = NSData::with_bytes(icon_bytes);
    if let Some(img) = NSImage::initWithData(NSImage::alloc(), &data) {
        let app = NSApplication::sharedApplication(mtm);
        // SAFETY: Passing a valid retained `&NSImage` on the main thread overrides the running
        // macOS Dock tile icon immediately, bypassing any stale LaunchServices/Dock icon cache.
        unsafe {
            app.setApplicationIconImage(Some(&img));
        }
    }
}

#[cfg(target_os = "macos")]
fn apply_macos_main_vibrancy(main_win: &tauri::WebviewWindow) {
    use tauri::window::{Color, Effect, EffectState, EffectsBuilder};

    let _ = main_win.set_background_color(Some(Color(0, 0, 0, 0)));
    let _ = main_win.set_effects(
        EffectsBuilder::new()
            .effect(Effect::UnderWindowBackground)
            .state(EffectState::Active)
            .build(),
    );
}

pub(crate) async fn cancel_in_flight_oauth_on_quit() -> bool {
    crate::remotes::cancel_google_drive_oauth().await
}

pub fn run() {
    let paths = HumaPaths::resolve();
    let prefs = load_desktop_prefs(&paths);
    let explicit_quit = Arc::new(AtomicBool::new(false));
    let close_to_tray = Arc::new(AtomicBool::new(prefs.close_to_tray));
    let popover_last_blur_ms = Arc::new(AtomicU64::new(0));
    let popover_pinned = Arc::new(AtomicBool::new(false));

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
            // 1. Clean retired macOS update bundles from prior atomic swaps & refresh stale icon cache
            let paths_for_boot = paths.clone();
            std::thread::spawn(move || {
                let _ = cleanup_retired_bundles_on_boot();
                let _ = ensure_macos_bundle_icon_cache_fresh(&paths_for_boot);
            });

            let resource_dir = app.path().resource_dir().ok();
            #[cfg(target_os = "macos")]
            {
                apply_macos_runtime_dock_icon(resource_dir.as_deref());
                if let Some(main_win) = app.get_webview_window("main") {
                    apply_macos_main_vibrancy(&main_win);
                }
                if let Some(popover) = app.get_webview_window(POPOVER_WINDOW_LABEL) {
                    crate::tray::apply_macos_popover_vibrancy(&popover);
                }
            }

            let engine = Arc::new(V2Engine::new(paths.clone()));
            let sync_service = Arc::new(SyncService::new(paths.clone(), Arc::clone(&engine)));
            let tailscale = Arc::new(TailscaleService::new(
                paths.clone(),
                resource_dir.clone(),
                Arc::clone(&engine),
            ));
            sync_service.set_tailscale_service(Arc::clone(&tailscale));

            let app_for_ts_state = app.handle().clone();
            tailscale.set_state_change_callback(Arc::new(move |report| {
                let _ = app_for_ts_state.emit("tailscale:state-changed", &report);
                refresh_tray_menu(&app_for_ts_state);
            }));

            let app_for_ts_progress = app.handle().clone();
            tailscale.set_progress_callback(Arc::new(move |prog| {
                let _ = app_for_ts_progress.emit("tailscale:sync-progress", &prog);
            }));

            let app_for_ts_pulled = app.handle().clone();
            let svc_for_ts_pulled = Arc::clone(&sync_service);
            tailscale.set_pulled_callback(Arc::new(move |ev| {
                let _ = app_for_ts_pulled.emit("sync:pulled", &ev);
                let _ = app_for_ts_pulled.emit("sessions:updated", ());
                let svc = Arc::clone(&svc_for_ts_pulled);
                tauri::async_runtime::spawn(async move {
                    svc.trigger_auto_mirror_after_external_pull().await;
                });
            }));

            // Push live `daemon:state-changed` events, emit `quota:invalidated` whenever
            // `lastUploadAt` advances, and refresh tray menu on every transition.
            let app_for_sync_events = app.handle().clone();
            let last_seen_upload_at = Arc::new(std::sync::Mutex::new(None::<String>));
            sync_service.set_state_change_callback(Arc::new(move |report| {
                let _ = app_for_sync_events.emit("daemon:state-changed", &report);
                if let Some(st) = report.state.as_ref() {
                    if let Some(upload_at) = st
                        .get("lastUploadAt")
                        .and_then(serde_json::Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        let changed = match last_seen_upload_at.lock() {
                            Ok(mut guard) => {
                                if guard.as_deref() != Some(upload_at) {
                                    *guard = Some(upload_at.to_string());
                                    true
                                } else {
                                    false
                                }
                            }
                            Err(_) => false,
                        };
                        if changed {
                            let remote_name = st
                                .get("lastSync")
                                .and_then(|s| s.get("remoteName"))
                                .and_then(serde_json::Value::as_str)
                                .or_else(|| {
                                    st.get("remoteName").and_then(serde_json::Value::as_str)
                                });
                            let _ = app_for_sync_events.emit(
                                "quota:invalidated",
                                serde_json::json!({
                                    "remoteName": remote_name,
                                    "uploadedAt": upload_at,
                                }),
                            );
                        }
                    }
                }
                refresh_tray_menu(&app_for_sync_events);
            }));

            let app_for_pull_events = app.handle().clone();
            sync_service.set_sync_pulled_callback(Arc::new(move |event| {
                let _ = app_for_pull_events.emit("sync:pulled", &event);
            }));

            let app_for_mirror_events = app.handle().clone();
            sync_service.set_auto_mirror_callback(Arc::new(move |report| {
                if report.mirrored_count > 0 || report.pending_antigravity_restart {
                    let _ = app_for_mirror_events.emit("auto-mirror:updated", ());
                    let _ = app_for_mirror_events.emit("harnesses:changed", ());
                }
                if report.mirrored_count > 0 {
                    let _ = app_for_mirror_events.emit("sessions:updated", ());
                }
            }));

            let app_for_mirror_progress = app.handle().clone();
            sync_service.set_auto_mirror_progress_callback(Arc::new(move |event| {
                let _ = app_for_mirror_progress.emit("auto-mirror:progress", &event);
                if !event.active {
                    let _ = app_for_mirror_progress.emit("auto-mirror:updated", ());
                    let _ = app_for_mirror_progress.emit("harnesses:changed", ());
                    if event.mirrored > 0 {
                        let _ = app_for_mirror_progress.emit("sessions:updated", ());
                    }
                }
            }));

            let app_for_mirror_reconciled = app.handle().clone();
            sync_service.set_auto_mirror_reconciled_callback(Arc::new(move || {
                let _ = app_for_mirror_reconciled.emit("auto-mirror:reconciled", ());
                let _ = app_for_mirror_reconciled.emit("auto-mirror:updated", ());
                let _ = app_for_mirror_reconciled.emit("harnesses:changed", ());
            }));

            let updater = Arc::new(
                UpdaterManager::new(
                    paths.clone(),
                    resource_dir.clone(),
                    env!("CARGO_PKG_VERSION").to_string(),
                )
                .with_sync_service(Arc::clone(&sync_service)),
            );

            app.manage(AppState {
                paths: paths.clone(),
                resource_dir: resource_dir.clone(),
                engine: Arc::clone(&engine),
                sync_service: Arc::clone(&sync_service),
                tailscale: Arc::clone(&tailscale),
                updater,
                explicit_quit: explicit_quit.clone(),
                close_to_tray: close_to_tray.clone(),
                popover_last_blur_ms: popover_last_blur_ms.clone(),
                popover_pinned: popover_pinned.clone(),
            });

            // 2. Setup adaptive system tray icon & menu
            if let Err(err) = setup_tray(app.handle()) {
                eprintln!("warning: failed to initialize system tray: {err}");
            }

            // 3. One-time safe v2.1.1 boot auto-heal (strips duplicate phantom Auto snapshots,
            //    dangling/superseded outbox events & orphan packs guarded by
            //    ~/.huma/v2/.coalesced-v211), then auto-start the in-process Tokio SyncService
            //    after onboarding is completed and Huma v2 is initialized.
            let app_for_sync = app.handle().clone();
            let paths_for_sync = paths.clone();
            let prefs_for_sync = prefs.clone();
            let engine_for_boot = Arc::clone(&engine);
            let svc_for_boot = Arc::clone(&sync_service);
            let ts_for_boot = Arc::clone(&tailscale);
            tauri::async_runtime::spawn(async move {
                let ts_boot_clone = Arc::clone(&ts_for_boot);
                tauri::async_runtime::spawn(async move {
                    ts_boot_clone.auto_connect_on_boot().await;
                });
                let engine_for_heal = Arc::clone(&engine_for_boot);
                match tokio::task::spawn_blocking(move || {
                    engine_for_heal.run_v210_boot_auto_heal_if_needed()
                })
                .await
                {
                    Ok(Ok(_)) => {}
                    Ok(Err(err)) => {
                        crate::sync_service::append_sync_log(
                            &paths_for_sync.v2_sync_log_path,
                            &format!(
                                "[auto-heal v2.1.1] warning: local coalescing failed: {}",
                                err.message
                            ),
                        );
                    }
                    Err(join_err) => {
                        eprintln!("warning: v2.1.1 boot auto-heal task failed: {join_err}");
                    }
                }

                if should_auto_start_daemon(&prefs_for_sync, paths_for_sync.is_initialized()) {
                    let _ = svc_for_boot.start(None, None, None, None).await;
                    let updated = svc_for_boot.status().await;
                    let _ = app_for_sync.emit("daemon:state-changed", &updated);
                    refresh_tray_menu(&app_for_sync);
                }
            });

            // 4. Start periodic update scheduler
            spawn_update_scheduler(app.handle().clone());

            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() == POPOVER_WINDOW_LABEL {
                match event {
                    WindowEvent::Focused(false) => {
                        let state = window.app_handle().state::<AppState>();
                        if should_hide_popover_on_blur(
                            window.is_visible().unwrap_or(true),
                            state.popover_pinned.load(Ordering::SeqCst),
                        ) {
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
                        api.prevent_close();
                        let already_quitting = state.explicit_quit.swap(true, Ordering::SeqCst);
                        if !already_quitting {
                            let app_handle = app.clone();
                            tauri::async_runtime::spawn(async move {
                                let _ = cancel_in_flight_oauth_on_quit().await;
                                let st = app_handle.state::<AppState>();
                                let _ = st.sync_service.stop(false).await;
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
            commands::set_harness_auto_mirror,
            commands::set_harness_auto_mirror_mode,
            commands::run_auto_mirror_now,
            commands::clear_harness_auto_mirrors,
            commands::setup_antigravity_skill,
            // In-Process Sync Service & Autostart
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
            // Pure-Rust v2 Timeline, Checkpoints & Sync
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
            commands::cancel_google_drive_oauth,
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
            commands::set_popover_pinned,
            commands::set_popover_appearance,
            commands::get_activity_heatmap,
            commands::quit_app,
            // Permissions & Onboarding
            commands::get_permissions_status,
            commands::open_system_permission_settings,
            commands::complete_onboarding,
            commands::reset_onboarding,
            // Self-Uninstall
            commands::preview_uninstall,
            commands::execute_uninstall,
            // New Huma v2 Pure-Rust Engine Commands (#47 / #53)
            commands::hydrate_head,
            commands::synthesize_heads,
            commands::search_sessions,
            commands::get_dlp_audit,
            commands::get_v1_migration_status,
            commands::run_v1_migration,
            commands::export_git_layout,
            commands::compact_remote,
            commands::gc_remote,
            commands::compact_local_storage,
            // Embedded Tailscale Mesh Networking & Direct Peer Sync
            commands::tailscale_status,
            commands::tailscale_connect,
            commands::tailscale_disconnect,
            commands::tailscale_logout,
            commands::tailscale_update_settings,
            commands::tailscale_refresh_peers,
            commands::tailscale_sync_peer,
        ]);

    let app = builder
        .build(tauri::generate_context!())
        .expect("error while building Huma Desktop");

    app.run(|app_handle, event| {
        #[cfg(target_os = "macos")]
        if let RunEvent::Reopen {
            has_visible_windows,
            ..
        } = &event
        {
            if !*has_visible_windows {
                show_main_window(app_handle);
            }
            return;
        }
        #[cfg(not(target_os = "macos"))]
        let _ = app_handle;
        if matches!(event, RunEvent::Exit) {
            let state = app_handle.state::<AppState>();
            let ts = Arc::clone(&state.tailscale);
            tauri::async_runtime::block_on(async move {
                let _ = cancel_in_flight_oauth_on_quit().await;
                ts.shutdown().await;
            });
        }
    });
}
