use crate::cli::{resolve_writable_cwd, run_huma_json, strip_ansi_escapes};
use crate::config::{load_desktop_prefs, now_iso_string, save_desktop_prefs, write_json_atomic};
use crate::error::IpcResult;
use crate::paths::HumaPaths;
use crate::types::{
    DaemonControlResponse, DaemonLogsResponse, DaemonStatusReport, DaemonStopResponse,
    DaemonSyncNowResponse,
};
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;

/// Parses `tasklist /FI "PID eq <pid>" /FO CSV /NH` output and matches the exact 2nd CSV column (PID).
/// Prevents substring false positives (e.g. PID `123` matching PID `1234` or memory `"123,456 K"`).
pub fn parse_windows_tasklist_csv_contains_pid(stdout: &str, pid: u32) -> bool {
    for raw_line in stdout.lines() {
        let line = raw_line.trim();
        if !line.starts_with('"') {
            continue;
        }
        // Extract CSV fields respecting quoted strings (`"Image Name","PID","Session Name",...`)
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

pub fn is_process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(unix)]
    {
        // SAFETY: `kill(pid, 0)` only probes process existence without sending a signal.
        let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
        if rc == 0 {
            return true;
        }
        let err = std::io::Error::last_os_error();
        err.raw_os_error() == Some(libc::EPERM)
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        let filter = format!("PID eq {pid}");
        let Ok(out) = std::process::Command::new("tasklist")
            .args(["/FI", &filter, "/FO", "CSV", "/NH"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        else {
            return false;
        };
        let stdout = String::from_utf8_lossy(&out.stdout);
        parse_windows_tasklist_csv_contains_pid(&stdout, pid)
    }
    #[cfg(not(any(unix, windows)))]
    {
        false
    }
}

pub fn read_daemon_pid(paths: &HumaPaths) -> Option<u32> {
    let raw = fs::read_to_string(&paths.daemon_pid_path).ok()?;
    let pid = raw.trim().parse::<u32>().ok()?;
    if pid > 0 {
        Some(pid)
    } else {
        None
    }
}

pub fn read_daemon_state(paths: &HumaPaths) -> Option<Value> {
    let raw = fs::read_to_string(&paths.daemon_state_path).ok()?;
    serde_json::from_str::<Value>(&raw).ok()
}

pub fn get_daemon_status_sync(paths: &HumaPaths) -> DaemonStatusReport {
    let pid = read_daemon_pid(paths);
    let state = read_daemon_state(paths);
    let log_path = paths.daemon_log_path.to_string_lossy().into_owned();

    if let Some(p) = pid {
        if is_process_alive(p) {
            return DaemonStatusReport {
                running: true,
                stale_pid_cleaned: false,
                pid: Some(p),
                state,
                log_path,
            };
        }

        // Clean stale PID and reflect stopped status cleanly
        let _ = fs::remove_file(&paths.daemon_pid_path);
        if let Some(mut st) = state {
            if st.get("status").and_then(Value::as_str) == Some("running") {
                if let Some(obj) = st.as_object_mut() {
                    let paused = obj.get("paused").and_then(Value::as_bool).unwrap_or(false);
                    obj.insert("status".to_string(), json!("stopped"));
                    obj.insert("pid".to_string(), Value::Null);
                    obj.insert(
                        "phase".to_string(),
                        json!(if paused { "paused" } else { "idle" }),
                    );
                    obj.insert("stoppedAt".to_string(), json!(now_iso_string()));
                }
                let _ = write_json_atomic(&paths.daemon_state_path, &st, 0o644);
            }
        }

        return DaemonStatusReport {
            running: false,
            stale_pid_cleaned: true,
            pid: None,
            state: read_daemon_state(paths),
            log_path,
        };
    }

    DaemonStatusReport {
        running: false,
        stale_pid_cleaned: false,
        pid: None,
        state,
        log_path,
    }
}

pub fn read_daemon_logs_sync(paths: &HumaPaths, tail_lines: usize) -> DaemonLogsResponse {
    let log_path = paths.daemon_log_path.to_string_lossy().into_owned();
    let max_lines = tail_lines.clamp(1, 5000);
    let Ok(content) = fs::read_to_string(&paths.daemon_log_path) else {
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

pub async fn start_daemon(
    paths: &HumaPaths,
    resource_dir: Option<PathBuf>,
    interval_seconds: Option<f64>,
    idle_seconds: Option<f64>,
    remote_name: Option<String>,
    auto_push: Option<bool>,
) -> IpcResult<DaemonStatusReport> {
    // Ensure writable huma_home / fallback working directory exists before spawning daemon
    let _ = resolve_writable_cwd(paths);

    // Remember that user explicitly wants daemon running
    let mut prefs = load_desktop_prefs(paths);
    if prefs.daemon_user_stopped {
        prefs.daemon_user_stopped = false;
        let _ = save_desktop_prefs(paths, &prefs);
    }

    let mut args = vec!["daemon".to_string(), "start".to_string()];
    if let Some(interval) = interval_seconds {
        if interval.is_finite() && interval > 0.0 {
            args.push("--interval".to_string());
            args.push(interval.to_string());
        }
    }
    if let Some(idle) = idle_seconds {
        if idle.is_finite() && idle >= 0.0 {
            args.push("--idle-seconds".to_string());
            args.push(idle.to_string());
        }
    }
    if let Some(remote) = remote_name {
        let trimmed = remote.trim();
        if !trimmed.is_empty() {
            args.push("--remote".to_string());
            args.push(crate::paths::validate_remote_name(trimmed)?);
        }
    }
    if auto_push == Some(false) {
        args.push("--no-push".to_string());
    }

    let val = run_huma_json(paths.clone(), resource_dir, args).await?;
    serde_json::from_value(val).or_else(|_| Ok(get_daemon_status_sync(paths)))
}

pub async fn stop_daemon(
    paths: &HumaPaths,
    resource_dir: Option<PathBuf>,
    mark_user_stopped: bool,
) -> IpcResult<DaemonStopResponse> {
    if mark_user_stopped {
        let mut prefs = load_desktop_prefs(paths);
        prefs.daemon_user_stopped = true;
        let _ = save_desktop_prefs(paths, &prefs);
    }

    match run_huma_json(
        paths.clone(),
        resource_dir,
        vec!["daemon".to_string(), "stop".to_string()],
    )
    .await
    {
        Ok(val) => Ok(serde_json::from_value(val).unwrap_or(DaemonStopResponse {
            stopped: true,
            was_running: false,
            pid: None,
        })),
        Err(_) => {
            // Native fallback: send SIGTERM directly if PID is alive
            let status = get_daemon_status_sync(paths);
            if !status.running {
                return Ok(DaemonStopResponse {
                    stopped: true,
                    was_running: false,
                    pid: None,
                });
            }
            let pid = status.pid.unwrap_or(0);
            #[cfg(unix)]
            if pid > 0 {
                unsafe {
                    libc::kill(pid as libc::pid_t, libc::SIGTERM);
                }
                for _ in 0..50 {
                    if !is_process_alive(pid) {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
                if is_process_alive(pid) {
                    unsafe {
                        libc::kill(pid as libc::pid_t, libc::SIGKILL);
                    }
                }
            }
            #[cfg(windows)]
            if pid > 0 {
                use std::os::windows::process::CommandExt;
                const CREATE_NO_WINDOW: u32 = 0x08000000;
                let _ = std::process::Command::new("taskkill")
                    .args(["/PID", &pid.to_string(), "/T", "/F"])
                    .creation_flags(CREATE_NO_WINDOW)
                    .output();
            }
            let _ = fs::remove_file(&paths.daemon_pid_path);
            Ok(DaemonStopResponse {
                stopped: true,
                was_running: true,
                pid: Some(pid),
            })
        }
    }
}

pub async fn pause_daemon(
    paths: &HumaPaths,
    resource_dir: Option<PathBuf>,
) -> IpcResult<DaemonControlResponse> {
    let val = run_huma_json(
        paths.clone(),
        resource_dir,
        vec!["daemon".to_string(), "pause".to_string()],
    )
    .await?;
    Ok(DaemonControlResponse {
        running: val.get("running").and_then(Value::as_bool).unwrap_or(false),
        pid: val.get("pid").and_then(Value::as_u64).map(|p| p as u32),
        paused: val.get("paused").and_then(Value::as_bool).unwrap_or(true),
        state: val.get("state").cloned().filter(|v| !v.is_null()),
    })
}

pub async fn resume_daemon(
    paths: &HumaPaths,
    resource_dir: Option<PathBuf>,
) -> IpcResult<DaemonControlResponse> {
    let val = run_huma_json(
        paths.clone(),
        resource_dir,
        vec!["daemon".to_string(), "resume".to_string()],
    )
    .await?;
    Ok(DaemonControlResponse {
        running: val.get("running").and_then(Value::as_bool).unwrap_or(false),
        pid: val.get("pid").and_then(Value::as_u64).map(|p| p as u32),
        paused: val.get("paused").and_then(Value::as_bool).unwrap_or(false),
        state: val.get("state").cloned().filter(|v| !v.is_null()),
    })
}

pub async fn sync_now_daemon(
    paths: &HumaPaths,
    resource_dir: Option<PathBuf>,
    remote_name: Option<String>,
    auto_push: Option<bool>,
) -> IpcResult<DaemonSyncNowResponse> {
    let mut args = vec!["daemon".to_string(), "sync-now".to_string()];
    if let Some(remote) = remote_name {
        let trimmed = remote.trim();
        if !trimmed.is_empty() {
            args.push("--remote".to_string());
            args.push(crate::paths::validate_remote_name(trimmed)?);
        }
    }
    if auto_push == Some(false) {
        args.push("--no-push".to_string());
    }
    let val = run_huma_json(paths.clone(), resource_dir, args).await?;
    Ok(DaemonSyncNowResponse {
        mode: val
            .get("mode")
            .and_then(Value::as_str)
            .unwrap_or("direct")
            .to_string(),
        triggered: val
            .get("triggered")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        completed: val
            .get("completed")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        pid: val.get("pid").and_then(Value::as_u64).map(|p| p as u32),
        summary: val.get("summary").cloned().filter(|v| !v.is_null()),
        state: val.get("state").cloned().filter(|v| !v.is_null()),
    })
}

/// Checks macOS LaunchAgent status (`~/Library/LaunchAgents/dev.huma.daemon.plist`).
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
