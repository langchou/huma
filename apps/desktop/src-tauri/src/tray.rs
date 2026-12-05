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
pub const POPOVER_LOGICAL_WIDTH: f64 = 368.0;
pub const POPOVER_LOGICAL_HEIGHT: f64 = 468.0;
pub const POPOVER_SHELL_HEIGHT_LOGICAL: u32 = 452;
pub const POPOVER_SHOULDER_LOGICAL: u32 = 10;
pub const POPOVER_BOTTOM_RADIUS_LOGICAL: u32 = 18;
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
        apply_macos_popover_vibrancy(&popover);
        let _ = popover.set_visible_on_all_workspaces(true);
    }
    let _ = popover.set_always_on_top(true);
    let _ = popover.show();
    let _ = popover.set_focus();
    let _ = app.emit_to(POPOVER_WINDOW_LABEL, "popover:shown", ());
}

#[inline]
fn is_inside_concave_shell(x: f64, y: f64, w: f64, h: f64, s: f64, r: f64) -> bool {
    if y < 0.0 || y >= h || x < 0.0 || x >= w {
        return false;
    }
    let (x_left, x_right) = if y < s && s > 0.0 {
        // Exact analytical inverse of SVG `M 0,0 Q s,0 s,s`:
        // B(t) = (s*(2t - t^2), s*t^2), t = sqrt(y/s) => x_left = s*(2*sqrt(y/s) - y/s).
        let u = (y / s).clamp(0.0, 1.0);
        let xl = s * (2.0 * u.sqrt() - u);
        (xl, w - xl)
    } else if y > h - r && r > 0.0 {
        let dy = y - (h - r);
        let dx = (r * r - dy * dy).max(0.0).sqrt();
        ((s + r) - dx, (w - s - r) + dx)
    } else {
        (s, w - s)
    };
    x >= x_left && x <= x_right
}

/// Generates a Retina-resolution RGBA PNG alpha mask matching `ConcaveShell.tsx`'s exact
/// concave-ear silhouette (`M 0,0 Q s,0 s,s` left & mirror right, rounded bottom corners,
/// and fully transparent bottom shadow apron for `y >= shell_height_pt`).
///
/// Uses 4×4 stratified supersampling along curved boundaries so macOS `NSVisualEffectView`
/// behind-window vibrancy clips with razor-smooth anti-aliased Retina edges.
pub fn generate_concave_mask_png(
    width_pt: u32,
    height_pt: u32,
    shell_height_pt: u32,
    shoulder_pt: u32,
    bottom_radius_pt: u32,
    scale: u32,
) -> Vec<u8> {
    let scale = scale.max(1);
    let w_pt = width_pt.max(1);
    let h_total_pt = height_pt.max(1);
    let h_shell_pt = shell_height_pt.min(h_total_pt);

    let img_w = w_pt.saturating_mul(scale);
    let img_h = h_total_pt.saturating_mul(scale);

    let w = f64::from(w_pt);
    let h = f64::from(h_shell_pt);
    let s = f64::from(shoulder_pt).min(w / 6.0).max(0.0);
    let r = f64::from(bottom_radius_pt)
        .min(((w - 2.0 * s) / 2.0).max(0.0))
        .min((h - s).max(0.0))
        .max(0.0);
    let scale_f = f64::from(scale);

    let shell_h_px = h_shell_pt.saturating_mul(scale);
    let s_px_ceil = (s * scale_f).ceil() as u32;
    let bottom_start_px = ((h - r).max(0.0) * scale_f).floor() as u32;
    let right_inner_px = img_w.saturating_sub(s_px_ceil);

    let mut rgba = vec![0u8; (img_w as usize) * (img_h as usize) * 4];

    for py in 0..img_h {
        if py >= shell_h_px {
            // Bottom shadow apron (`y >= shell_height_pt`) remains completely transparent.
            continue;
        }
        let row_offset = (py as usize) * (img_w as usize) * 4;
        let in_middle_band = py >= s_px_ceil && py < bottom_start_px;

        for px in 0..img_w {
            let alpha = if in_middle_band && px >= s_px_ceil && px < right_inner_px {
                255u8
            } else {
                let mut hits = 0u32;
                for sy in 0..4u32 {
                    let y = (f64::from(py) + (f64::from(sy) + 0.5) * 0.25) / scale_f;
                    for sx in 0..4u32 {
                        let x = (f64::from(px) + (f64::from(sx) + 0.5) * 0.25) / scale_f;
                        if is_inside_concave_shell(x, y, w, h, s, r) {
                            hits += 1;
                        }
                    }
                }
                ((hits * 255 + 8) / 16) as u8
            };

            if alpha > 0 {
                let idx = row_offset + (px as usize) * 4;
                rgba[idx] = 255;
                rgba[idx + 1] = 255;
                rgba[idx + 2] = 255;
                rgba[idx + 3] = alpha;
            }
        }
    }

    let mut png_bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut png_bytes, img_w, img_h);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder.write_header().expect("valid concave mask PNG header");
        writer
            .write_image_data(&rgba)
            .expect("valid concave mask PNG pixels");
    }
    png_bytes
}

#[cfg(target_os = "macos")]
fn apply_macos_popover_vibrancy_on_main(
    popover: &tauri::WebviewWindow,
    mtm: objc2::MainThreadMarker,
) {
    use objc2::{AnyThread, ClassType, MainThreadOnly};
    use objc2_app_kit::{
        NSAutoresizingMaskOptions, NSColor, NSImage, NSVisualEffectBlendingMode,
        NSVisualEffectMaterial, NSVisualEffectState, NSVisualEffectView, NSWindow,
        NSWindowOrderingMode,
    };
    use objc2_foundation::{NSData, NSObjectProtocol, NSSize};

    let Ok(raw_win) = popover.ns_window() else {
        return;
    };
    if raw_win.is_null() {
        return;
    }

    // SAFETY: `popover.ns_window()` yields Tauri's live `NSWindow` pointer, and `mtm` proves
    // we are executing on the macOS AppKit main thread.
    let ns_win: &NSWindow = unsafe { &*raw_win.cast::<NSWindow>() };
    ns_win.setOpaque(false);
    ns_win.setBackgroundColor(Some(&NSColor::clearColor()));

    let Some(content_view) = ns_win.contentView() else {
        return;
    };

    // Idempotent guard: never attach duplicate `NSVisualEffectView` layers.
    let subviews = content_view.subviews();
    if subviews
        .iter()
        .any(|view| view.isKindOfClass(NSVisualEffectView::class()))
    {
        return;
    }

    let bounds = content_view.bounds();
    let vev = NSVisualEffectView::initWithFrame(NSVisualEffectView::alloc(mtm), bounds);
    vev.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
    );
    vev.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
    vev.setMaterial(NSVisualEffectMaterial::Popover);
    vev.setState(NSVisualEffectState::Active);

    let mask_png = generate_concave_mask_png(
        POPOVER_LOGICAL_WIDTH as u32,
        POPOVER_LOGICAL_HEIGHT as u32,
        POPOVER_SHELL_HEIGHT_LOGICAL,
        POPOVER_SHOULDER_LOGICAL,
        POPOVER_BOTTOM_RADIUS_LOGICAL,
        2,
    );
    let mask_data = NSData::with_bytes(&mask_png);
    if let Some(mask_img) = NSImage::initWithData(NSImage::alloc(), &mask_data) {
        mask_img.setSize(NSSize::new(POPOVER_LOGICAL_WIDTH, POPOVER_LOGICAL_HEIGHT));
        vev.setMaskImage(Some(&mask_img));
    }

    let first_subview = subviews.firstObject();
    content_view.addSubview_positioned_relativeTo(
        &vev,
        NSWindowOrderingMode::Below,
        first_subview.as_deref(),
    );
}

/// Attaches a native macOS behind-window frosted glass `NSVisualEffectView` masked to Huma's
/// concave-ear silhouette beneath the popover's transparent `WKWebView`. Safe to call multiple
/// times (idempotent) and from any thread.
#[cfg(target_os = "macos")]
pub fn apply_macos_popover_vibrancy(popover: &tauri::WebviewWindow) {
    if let Some(mtm) = objc2::MainThreadMarker::new() {
        apply_macos_popover_vibrancy_on_main(popover, mtm);
        return;
    }
    let popover_clone = popover.clone();
    let _ = popover.run_on_main_thread(move || {
        if let Some(mtm) = objc2::MainThreadMarker::new() {
            apply_macos_popover_vibrancy_on_main(&popover_clone, mtm);
        }
    });
}

#[cfg(target_os = "macos")]
fn set_macos_window_appearance_on_main(window: &tauri::WebviewWindow, theme: &str) {
    use objc2_app_kit::{
        NSAppearance, NSAppearanceCustomization, NSAppearanceNameAqua, NSAppearanceNameDarkAqua,
        NSWindow,
    };

    let Ok(raw_win) = window.ns_window() else {
        return;
    };
    if raw_win.is_null() {
        return;
    }

    // SAFETY: `window.ns_window()` yields Tauri's live `NSWindow` pointer on the main thread,
    // and AppKit's static `NSAppearanceName*` constants are valid immutable `NSString` globals.
    let ns_win: &NSWindow = unsafe { &*raw_win.cast::<NSWindow>() };
    let appearance = match theme.trim().to_ascii_lowercase().as_str() {
        "dark" => NSAppearance::appearanceNamed(unsafe { NSAppearanceNameDarkAqua }),
        "light" => NSAppearance::appearanceNamed(unsafe { NSAppearanceNameAqua }),
        _ => None,
    };
    ns_win.setAppearance(appearance.as_deref());
}

/// Synchronizes a macOS `NSWindow` (and its behind-window `NSVisualEffectView`) to dark,
/// light, or live macOS system appearance. Safe to call from any thread.
#[cfg(target_os = "macos")]
pub fn set_macos_window_appearance(window: &tauri::WebviewWindow, theme: &str) {
    if objc2::MainThreadMarker::new().is_some() {
        set_macos_window_appearance_on_main(window, theme);
        return;
    }
    let window_clone = window.clone();
    let theme_owned = theme.to_string();
    let _ = window.run_on_main_thread(move || {
        set_macos_window_appearance_on_main(&window_clone, &theme_owned);
    });
}

/// Synchronizes both the `popover` and `main` `NSWindow`s (and their behind-window
/// `NSVisualEffectView`s) to dark, light, or live macOS system appearance.
#[cfg(target_os = "macos")]
pub fn set_macos_popover_appearance(popover: &tauri::WebviewWindow, theme: &str) {
    set_macos_window_appearance(popover, theme);
    if let Some(main_win) = popover.app_handle().get_webview_window("main") {
        set_macos_window_appearance(&main_win, theme);
    }
}

pub(crate) fn format_daemon_status_label(report: &DaemonStatusReport, is_zh: bool) -> String {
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
        "pulling" => {
            if is_zh {
                "后台同步：正在拉取…".to_string()
            } else {
                "Daemon: Pulling…".to_string()
            }
        }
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

pub(crate) fn format_tray_update_label(
    update_phase: UpdatePhase,
    latest_version: Option<&str>,
    is_zh: bool,
) -> String {
    let clean_ver = latest_version
        .map(|v| v.trim().trim_start_matches(['v', 'V']))
        .filter(|v| !v.is_empty());
    match (update_phase, clean_ver) {
        (UpdatePhase::ReadyToRestart, Some(ver)) => {
            if is_zh {
                format!("重启以更新至 v{ver}")
            } else {
                format!("Restart to Update to v{ver}")
            }
        }
        (UpdatePhase::ReadyToRestart, None) => {
            if is_zh {
                "重启以更新…".to_string()
            } else {
                "Restart to Update…".to_string()
            }
        }
        (UpdatePhase::Available, Some(ver)) => {
            if is_zh {
                format!("新版本可用：v{ver}…")
            } else {
                format!("Update Available: v{ver}…")
            }
        }
        (
            UpdatePhase::Downloading
            | UpdatePhase::Reconnecting
            | UpdatePhase::Verifying
            | UpdatePhase::Unpacking,
            Some(ver),
        ) => {
            if is_zh {
                format!("正在更新 v{ver}…")
            } else {
                format!("Updating to v{ver}…")
            }
        }
        (
            UpdatePhase::Downloading
            | UpdatePhase::Reconnecting
            | UpdatePhase::Verifying
            | UpdatePhase::Unpacking,
            None,
        ) => {
            if is_zh {
                "正在更新…".to_string()
            } else {
                "Updating…".to_string()
            }
        }
        (UpdatePhase::Error, _) => {
            if is_zh {
                "更新失败 — 重试…".to_string()
            } else {
                "Update Failed — Retry…".to_string()
            }
        }
        _ => {
            if is_zh {
                "检查更新…".to_string()
            } else {
                "Check for Updates…".to_string()
            }
        }
    }
}

pub(crate) fn should_open_update_modal_on_tray_click(phase: UpdatePhase) -> bool {
    matches!(
        phase,
        UpdatePhase::Available
            | UpdatePhase::Downloading
            | UpdatePhase::Reconnecting
            | UpdatePhase::Verifying
            | UpdatePhase::Unpacking
            | UpdatePhase::ReadyToRestart
            | UpdatePhase::Error
    )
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
    let update_label = format_tray_update_label(update_phase, latest_version, is_zh);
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
                        if should_open_update_modal_on_tray_click(ustate.phase) {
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
                                if matches!(
                                    st.phase,
                                    UpdatePhase::Available | UpdatePhase::ReadyToRestart
                                ) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn decode_rgba(png_bytes: &[u8]) -> (u32, u32, Vec<u8>) {
        let decoder = png::Decoder::new(Cursor::new(png_bytes));
        let mut reader = decoder.read_info().expect("decode concave mask PNG header");
        let mut buf = vec![0u8; reader.output_buffer_size().expect("mask buffer size")];
        let info = reader.next_frame(&mut buf).expect("decode concave mask frame");
        assert_eq!(info.color_type, png::ColorType::Rgba);
        assert_eq!(info.bit_depth, png::BitDepth::Eight);
        buf.truncate(info.buffer_size());
        (info.width, info.height, buf)
    }

    fn alpha_at(rgba: &[u8], width: u32, px: u32, py: u32) -> u8 {
        let idx = ((py as usize) * (width as usize) + (px as usize)) * 4 + 3;
        rgba[idx]
    }

    #[test]
    fn concave_mask_png_matches_exact_retina_geometry_and_transparent_apron() {
        let bytes = generate_concave_mask_png(368, 468, 452, 10, 18, 2);
        assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));

        let (w, h, rgba) = decode_rgba(&bytes);
        assert_eq!((w, h), (736, 936));

        // Top-left concave ear flare interior (x=7.25pt < 10pt shoulder, y=0.75pt => x_left=4.73pt)
        assert_eq!(alpha_at(&rgba, w, 14, 1), 255);
        // Mirror right concave ear flare interior
        assert_eq!(alpha_at(&rgba, w, w - 15, 1), 255);
        // Top-center along menu bar seam is fully opaque
        assert_eq!(alpha_at(&rgba, w, 368, 1), 255);
        // Exterior directly beneath the left concave ear is fully transparent
        assert_eq!(alpha_at(&rgba, w, 2, 16), 0);
        // Mirror exterior directly beneath the right concave ear is fully transparent
        assert_eq!(alpha_at(&rgba, w, w - 3, 16), 0);
        // Center body is fully opaque
        assert_eq!(alpha_at(&rgba, w, 368, 350), 255);
        // Left & right side gutters outside the 348pt body are transparent
        assert_eq!(alpha_at(&rgba, w, 8, 350), 0);
        assert_eq!(alpha_at(&rgba, w, w - 9, 350), 0);
        // Bottom-left rounded corner exterior (`x=10.75pt, y=451.75pt`) is transparent
        assert_eq!(alpha_at(&rgba, w, 20 + 1, 452 * 2 - 1), 0);
        // Mirror bottom-right rounded corner exterior is transparent
        assert_eq!(alpha_at(&rgba, w, w - 22, 452 * 2 - 1), 0);
        // Bottom center just inside shell bottom edge is opaque
        assert_eq!(alpha_at(&rgba, w, 368, 452 * 2 - 2), 255);
        // Bottom 16pt shadow apron (`y >= 452pt`) is completely transparent
        assert_eq!(alpha_at(&rgba, w, 368, 452 * 2), 0);
        assert_eq!(alpha_at(&rgba, w, 368, 460 * 2), 0);
        assert_eq!(alpha_at(&rgba, w, 368, 468 * 2 - 1), 0);
    }

    #[test]
    fn concave_mask_png_has_smooth_antialiased_boundary_and_exact_bezier_symmetry() {
        let bytes = generate_concave_mask_png(368, 468, 452, 10, 18, 2);
        let (w, _h, rgba) = decode_rgba(&bytes);

        // Verify exact left-right mirror symmetry across top concave ears and bottom corners
        for py in [1u32, 4, 8, 14, 19, 870, 890, 902] {
            for px in 0..368u32 {
                assert_eq!(
                    alpha_at(&rgba, w, px, py),
                    alpha_at(&rgba, w, w - 1 - px, py),
                    "horizontal symmetry mismatch at ({px}, {py})"
                );
            }
        }

        // Verify 4x4 supersampling produces intermediate anti-aliased alpha along the ear curve
        let mut saw_antialiased_ear = false;
        for py in 0..20u32 {
            for px in 0..20u32 {
                let a = alpha_at(&rgba, w, px, py);
                if a > 0 && a < 255 {
                    saw_antialiased_ear = true;
                    break;
                }
            }
        }
        assert!(
            saw_antialiased_ear,
            "expected smooth anti-aliased pixels along concave quadratic ear fillet"
        );
    }
}
