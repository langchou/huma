use crate::config::{read_update_config_value, write_bytes_atomic};
pub use crate::error::strip_ansi_escapes;
use crate::error::{IpcError, IpcResult};
use crate::paths::{
    build_enriched_path, default_local_cli_path, find_binary_in_path, is_executable_file,
    locate_bundled_cli, resolve_huma_cli, user_home_dir, HumaPaths,
};
use crate::types::{InstallBundledCliResponse, ToolAvailabilityResponse};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;
use tokio::io::AsyncReadExt;

pub const DEFAULT_NO_PROXY: &str = "127.0.0.1,localhost,::1,.local";

const PROXY_ENV_KEYS: &[&str] = &[
    "HTTPS_PROXY",
    "https_proxy",
    "HTTP_PROXY",
    "http_proxy",
    "ALL_PROXY",
    "all_proxy",
];

#[derive(Debug, Clone)]
pub struct CliOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

fn is_root_or_unsafe_cwd(path: &Path) -> bool {
    if path.as_os_str().is_empty() || path == Path::new("/") || path == Path::new(".") {
        return true;
    }
    path.is_absolute() && path.parent().is_none()
}

fn is_writable_dir(path: &Path) -> bool {
    if is_root_or_unsafe_cwd(path) {
        return false;
    }
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_dir() || meta.permissions().readonly() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let Ok(cpath) = CString::new(path.as_os_str().as_bytes()) else {
            return false;
        };
        // SAFETY: `cpath` is a valid NUL-terminated path string.
        unsafe { libc::access(cpath.as_ptr(), libc::W_OK | libc::X_OK) == 0 }
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Resolves a guaranteed writable, non-root working directory using explicit fallback candidates.
/// Ensures `huma_home` exists if writable, falling back to `user_home`, then `temp_dir` — NEVER `"/"`.
pub fn resolve_writable_cwd_with_fallbacks(
    huma_home: &Path,
    user_home: Option<&Path>,
    temp_dir: &Path,
) -> PathBuf {
    if !is_root_or_unsafe_cwd(huma_home) {
        if !huma_home.exists() {
            let _ = fs::create_dir_all(huma_home);
        }
        if is_writable_dir(huma_home) {
            return huma_home.to_path_buf();
        }
    }

    if let Some(home) = user_home {
        if is_writable_dir(home) {
            return home.to_path_buf();
        }
    }

    if !is_root_or_unsafe_cwd(temp_dir) {
        if !temp_dir.exists() {
            let _ = fs::create_dir_all(temp_dir);
        }
        if is_writable_dir(temp_dir) {
            return temp_dir.to_path_buf();
        }
    }

    let fallback = temp_dir.join("huma-work");
    let _ = fs::create_dir_all(&fallback);
    fallback
}

/// Ensures a writable working directory for spawned `huma` child processes so Finder-launched
/// macOS `.app` bundles (which inherit `cwd = "/"`) NEVER cause `wrangler` or `huma` to write
/// relative cache paths into `"/"`.
pub fn resolve_writable_cwd(paths: &HumaPaths) -> PathBuf {
    let home = user_home_dir();
    let temp = std::env::temp_dir();
    resolve_writable_cwd_with_fallbacks(&paths.home, Some(&home), &temp)
}

fn resolve_fallback_writable_cwd() -> PathBuf {
    let home = user_home_dir();
    let temp = std::env::temp_dir();
    resolve_writable_cwd_with_fallbacks(&home, Some(&home), &temp)
}

fn read_configured_proxy(paths: &HumaPaths) -> Option<String> {
    read_update_config_value(paths)
        .get("proxy")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn has_any_proxy_env(existing_env: &[(String, String)]) -> bool {
    existing_env.iter().any(|(k, v)| {
        PROXY_ENV_KEYS
            .iter()
            .any(|expected| k.eq_ignore_ascii_case(expected))
            && !v.trim().is_empty()
    })
}

fn has_no_proxy_env(existing_env: &[(String, String)]) -> bool {
    existing_env
        .iter()
        .any(|(k, v)| k.eq_ignore_ascii_case("NO_PROXY") && !v.trim().is_empty())
}

/// Computes proxy environment variables to inject into spawned `huma`/`git` child processes.
///
/// - If any `HTTP(S)_PROXY` / `ALL_PROXY` env var is already set in `existing_env`
///   (case-insensitively for Windows compatibility), returns empty so explicit shell/process proxy
///   configuration is preserved untouched.
/// - Otherwise resolves `config_proxy` > `system_proxy` after strict URL validation (rejecting
///   control characters, whitespace, and disallowed schemes):
///   - For `http://`/`https://` proxies, injects `HTTP_PROXY`/`HTTPS_PROXY`/`http_proxy`/`https_proxy`.
///   - For `socks*` proxies, injects ONLY `ALL_PROXY`/`all_proxy` so Node `undici` (used by
///     `wrangler`) does not choke on SOCKS schemes in `HTTP_PROXY`/`HTTPS_PROXY`.
///   - Always adds `NO_PROXY`/`no_proxy = "127.0.0.1,localhost,::1,.local"` when unset.
pub fn compute_child_proxy_env(
    existing_env: &[(String, String)],
    config_proxy: Option<&str>,
    system_proxy: Option<&str>,
) -> Vec<(String, String)> {
    if has_any_proxy_env(existing_env) {
        return Vec::new();
    }

    let Some(proxy_url) = config_proxy
        .and_then(crate::updater::sanitize_proxy_url)
        .or_else(|| system_proxy.and_then(crate::updater::sanitize_proxy_url))
    else {
        return Vec::new();
    };

    let mut injected = if proxy_url.to_ascii_lowercase().starts_with("socks") {
        vec![
            ("ALL_PROXY".to_string(), proxy_url.clone()),
            ("all_proxy".to_string(), proxy_url),
        ]
    } else {
        vec![
            ("HTTP_PROXY".to_string(), proxy_url.clone()),
            ("HTTPS_PROXY".to_string(), proxy_url.clone()),
            ("http_proxy".to_string(), proxy_url.clone()),
            ("https_proxy".to_string(), proxy_url),
        ]
    };

    if !has_no_proxy_env(existing_env) {
        injected.push(("NO_PROXY".to_string(), DEFAULT_NO_PROXY.to_string()));
        injected.push(("no_proxy".to_string(), DEFAULT_NO_PROXY.to_string()));
    }

    injected
}

fn collect_cmd_env_pairs(
    extra_bin_dir: Option<&Path>,
    config_proxy: Option<&str>,
) -> Vec<(String, String)> {
    let mut env_pairs = vec![
        ("NO_COLOR".to_string(), "1".to_string()),
        ("FORCE_COLOR".to_string(), "0".to_string()),
        ("WRANGLER_SEND_METRICS".to_string(), "false".to_string()),
        ("GIT_TERMINAL_PROMPT".to_string(), "0".to_string()),
        ("PATH".to_string(), build_enriched_path(extra_bin_dir)),
    ];

    let current_env: Vec<(String, String)> = std::env::vars().collect();
    let valid_config_proxy = config_proxy.and_then(crate::updater::sanitize_proxy_url);
    let system_proxy: Option<String> =
        if !has_any_proxy_env(&current_env) && valid_config_proxy.is_none() {
            #[cfg(target_os = "macos")]
            {
                crate::updater::discover_macos_system_proxy()
            }
            #[cfg(not(target_os = "macos"))]
            {
                None
            }
        } else {
            None
        };

    env_pairs.extend(compute_child_proxy_env(
        &current_env,
        valid_config_proxy.as_deref(),
        system_proxy.as_deref(),
    ));
    env_pairs
}

fn configure_cmd_env(
    cmd: &mut Command,
    extra_bin_dir: Option<&Path>,
    config_proxy: Option<&str>,
) {
    for (key, val) in collect_cmd_env_pairs(extra_bin_dir, config_proxy) {
        cmd.env(key, val);
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
}

fn parse_json_stdout(stdout: &str) -> Option<Value> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        return Some(v);
    }
    let cleaned = strip_ansi_escapes(trimmed);
    let candidate = cleaned.trim();
    if let Ok(v) = serde_json::from_str::<Value>(candidate) {
        return Some(v);
    }
    // Fallback: locate the first top-level JSON object or array if stdout has leading noise
    for (idx, ch) in candidate.char_indices() {
        if ch == '{' || ch == '[' {
            if let Ok(v) = serde_json::from_str::<Value>(&candidate[idx..]) {
                return Some(v);
            }
        }
    }
    None
}

pub fn format_cli_error(subcmd: &[String], output: &CliOutput) -> IpcError {
    let clean_stderr = strip_ansi_escapes(&output.stderr);
    let clean_stdout = strip_ansi_escapes(&output.stdout);
    let stderr = clean_stderr.trim();
    let stdout = clean_stdout.trim();
    let raw_detail = if !stderr.is_empty() {
        stderr.to_string()
    } else if !stdout.is_empty() {
        stdout.to_string()
    } else {
        format!("exit code {}", output.exit_code)
    };

    let non_empty_lines: Vec<&str> = raw_detail
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();

    let summary = format!("huma {} failed", subcmd.join(" "));
    let first_line = non_empty_lines
        .first()
        .copied()
        .unwrap_or(summary.as_str())
        .to_string();

    // Deduplicate lines equal to `first_line` or consecutive identical lines so the GUI never
    // renders repeated messages like `错误: ... (错误: ...)`.
    let mut extra_lines: Vec<&str> = Vec::new();
    for &line in non_empty_lines.iter().skip(1) {
        if line == first_line {
            continue;
        }
        if extra_lines.last().copied() == Some(line) {
            continue;
        }
        extra_lines.push(line);
    }
    let extra_detail = extra_lines.join("\n");

    let lower = raw_detail.to_ascii_lowercase();
    if lower.contains("not initialized") || lower.contains("run \"huma init\"") {
        return if extra_detail.is_empty() {
            IpcError::new("NOT_INITIALIZED", first_line)
        } else {
            IpcError::with_detail("NOT_INITIALIZED", first_line, extra_detail)
        };
    }

    if extra_detail.is_empty() {
        IpcError::new("CLI_ERROR", first_line)
    } else {
        IpcError::cli(first_line, extra_detail)
    }
}

pub fn run_huma_raw(
    paths: &HumaPaths,
    resource_dir: Option<&Path>,
    args: &[String],
    with_json_flag: bool,
) -> IpcResult<CliOutput> {
    run_huma_raw_with_qos(paths, resource_dir, args, with_json_flag, None)
}

pub fn run_huma_raw_with_qos(
    paths: &HumaPaths,
    resource_dir: Option<&Path>,
    args: &[String],
    with_json_flag: bool,
    resource_profile: Option<&str>,
) -> IpcResult<CliOutput> {
    let bin = resolve_huma_cli(resource_dir).ok_or_else(|| {
        IpcError::new(
            "CLI_NOT_FOUND",
            "Could not locate the `huma` CLI binary (neither bundled nor on PATH).",
        )
    })?;

    let mut full_args: Vec<String> = Vec::with_capacity(args.len() + 3);
    full_args.push("--home".to_string());
    full_args.push(paths.home.to_string_lossy().into_owned());
    if with_json_flag {
        full_args.push("--json".to_string());
    }
    full_args.extend(args.iter().cloned());

    let cwd = resolve_writable_cwd(paths);
    let config_proxy = read_configured_proxy(paths);

    #[cfg(target_os = "macos")]
    let mut cmd = {
        let taskpolicy = Path::new("/usr/sbin/taskpolicy");
        if let Some(prefix) = resource_profile
            .and_then(crate::daemon::macos_taskpolicy_launch_prefix)
            .filter(|_| is_executable_file(taskpolicy))
        {
            let mut c = Command::new(taskpolicy);
            c.args(prefix).arg(&bin).args(&full_args).current_dir(&cwd);
            c
        } else {
            let mut c = Command::new(&bin);
            c.args(&full_args).current_dir(&cwd);
            c
        }
    };

    #[cfg(not(target_os = "macos"))]
    let mut cmd = {
        let mut c = Command::new(&bin);
        c.args(&full_args).current_dir(&cwd);
        c
    };

    configure_cmd_env(&mut cmd, bin.parent(), config_proxy.as_deref());

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        if let Some(profile) = resource_profile {
            cmd.creation_flags(crate::daemon::windows_daemon_creation_flags(profile));
        }
    }

    #[cfg(not(any(target_os = "macos", windows)))]
    let _ = resource_profile;

    let output: Output = cmd.output().map_err(|e| {
        IpcError::with_detail(
            "CLI_SPAWN_ERROR",
            format!("Failed to execute {}", bin.display()),
            e.to_string(),
        )
    })?;

    Ok(CliOutput {
        exit_code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

pub async fn run_huma_json(
    paths: HumaPaths,
    resource_dir: Option<PathBuf>,
    args: Vec<String>,
) -> IpcResult<Value> {
    run_huma_json_with_qos(paths, resource_dir, args, None).await
}

pub async fn run_huma_json_with_qos(
    paths: HumaPaths,
    resource_dir: Option<PathBuf>,
    args: Vec<String>,
    resource_profile: Option<&str>,
) -> IpcResult<Value> {
    let profile_owned = resource_profile.map(ToString::to_string);
    tokio::task::spawn_blocking(move || {
        let out = run_huma_raw_with_qos(
            &paths,
            resource_dir.as_deref(),
            &args,
            true,
            profile_owned.as_deref(),
        )?;
        if out.exit_code != 0 {
            return Err(format_cli_error(&args, &out));
        }
        parse_json_stdout(&out.stdout).ok_or_else(|| {
            let cleaned = strip_ansi_escapes(&out.stdout);
            IpcError::with_detail(
                "PARSE_ERROR",
                format!("huma {} returned invalid JSON output", args.join(" ")),
                cleaned.chars().take(400).collect::<String>(),
            )
        })
    })
    .await
    .map_err(|e| IpcError::internal(format!("Background CLI task failed: {e}")))?
}

/// Runs `huma --home <home> --json <args...>` with extra child-process environment variables
/// (for passing secrets such as `HUMA_GDRIVE_CLIENT_SECRET` / `HUMA_REMOTE_PASSPHRASE` without
/// ever exposing them in CLI argv) and enforces an upper-bound execution timeout.
pub async fn run_huma_json_with_env(
    paths: HumaPaths,
    resource_dir: Option<PathBuf>,
    args: Vec<String>,
    extra_env: Vec<(String, String)>,
    timeout: Duration,
) -> IpcResult<Value> {
    let paths_for_prep = paths.clone();
    let res_for_prep = resource_dir.clone();
    let (bin, cwd, base_env) = tokio::task::spawn_blocking(move || -> IpcResult<_> {
        let bin = resolve_huma_cli(res_for_prep.as_deref()).ok_or_else(|| {
            IpcError::new(
                "CLI_NOT_FOUND",
                "Could not locate the `huma` CLI binary (neither bundled nor on PATH).",
            )
        })?;
        let cwd = resolve_writable_cwd(&paths_for_prep);
        let config_proxy = read_configured_proxy(&paths_for_prep);
        let base_env = collect_cmd_env_pairs(bin.parent(), config_proxy.as_deref());
        Ok((bin, cwd, base_env))
    })
    .await
    .map_err(|e| IpcError::internal(format!("CLI preparation task failed: {e}")))??;

    let mut full_args: Vec<String> = Vec::with_capacity(args.len() + 3);
    full_args.push("--home".to_string());
    full_args.push(paths.home.to_string_lossy().into_owned());
    full_args.push("--json".to_string());
    full_args.extend(args.iter().cloned());

    let mut cmd = tokio::process::Command::new(&bin);
    cmd.args(&full_args)
        .current_dir(&cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    for (key, val) in base_env {
        cmd.env(key, val);
    }
    for (key, val) in extra_env {
        cmd.env(key, val);
    }

    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd.spawn().map_err(|e| {
        IpcError::with_detail(
            "CLI_SPAWN_ERROR",
            format!("Failed to execute {}", bin.display()),
            e.to_string(),
        )
    })?;

    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();

    let stdout_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stdout_pipe.take() {
            let _ = pipe.read_to_end(&mut buf).await;
        }
        buf
    });
    let stderr_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stderr_pipe.take() {
            let _ = pipe.read_to_end(&mut buf).await;
        }
        buf
    });

    let status = match tokio::time::timeout(timeout, child.wait()).await {
        Ok(wait_res) => wait_res.map_err(|e| {
            IpcError::with_detail(
                "CLI_SPAWN_ERROR",
                format!("Failed waiting for {}", bin.display()),
                e.to_string(),
            )
        })?,
        Err(_) => {
            let _ = child.kill().await;
            stdout_task.abort();
            stderr_task.abort();
            return Err(IpcError::new(
                "CLI_TIMEOUT",
                format!(
                    "Timed out after {}s waiting for huma {}",
                    timeout.as_secs(),
                    args.join(" ")
                ),
            ));
        }
    };

    let stdout_bytes = stdout_task.await.unwrap_or_default();
    let stderr_bytes = stderr_task.await.unwrap_or_default();
    let out = CliOutput {
        exit_code: status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
        stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
    };

    if out.exit_code != 0 {
        return Err(format_cli_error(&args, &out));
    }

    parse_json_stdout(&out.stdout).ok_or_else(|| {
        let cleaned = strip_ansi_escapes(&out.stdout);
        IpcError::with_detail(
            "PARSE_ERROR",
            format!("huma {} returned invalid JSON output", args.join(" ")),
            cleaned.chars().take(400).collect::<String>(),
        )
    })
}

/// Runs `huma <args> --json` and parses JSON stdout even if the process returns a non-zero exit code
/// (needed for `huma remote verify --json` and `huma merge --json` when `ok: false` / `skippedDirty: true`).
pub async fn run_huma_json_allow_nonzero(
    paths: HumaPaths,
    resource_dir: Option<PathBuf>,
    args: Vec<String>,
) -> IpcResult<(i32, Value)> {
    tokio::task::spawn_blocking(move || {
        let out = run_huma_raw(&paths, resource_dir.as_deref(), &args, true)?;
        if let Some(val) = parse_json_stdout(&out.stdout) {
            return Ok((out.exit_code, val));
        }
        Err(format_cli_error(&args, &out))
    })
    .await
    .map_err(|e| IpcError::internal(format!("Background CLI task failed: {e}")))?
}

pub fn probe_cli_version(cli_path: &Path) -> Option<String> {
    let mut cmd = Command::new(cli_path);
    cmd.arg("--version")
        .current_dir(resolve_fallback_writable_cwd());
    configure_cmd_env(&mut cmd, cli_path.parent(), None);
    let output = cmd.output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = strip_ansi_escapes(&String::from_utf8_lossy(&output.stdout))
        .trim()
        .to_string();
    if text.is_empty() {
        return None;
    }
    // `huma --version` prints e.g. `0.3.0` or `huma 0.3.0`
    let ver = text
        .split_whitespace()
        .last()
        .unwrap_or(&text)
        .trim_start_matches('v')
        .to_string();
    if ver.is_empty() {
        None
    } else {
        Some(ver)
    }
}

pub fn run_git_sync(repo_dir: &Path, args: &[String]) -> IpcResult<CliOutput> {
    let git_bin = find_binary_in_path("git", None).unwrap_or_else(|| PathBuf::from("git"));
    let cwd = if is_writable_dir(repo_dir) {
        repo_dir.to_path_buf()
    } else {
        resolve_fallback_writable_cwd()
    };
    let config_proxy = repo_dir.parent().and_then(|parent| {
        let candidate = HumaPaths::from_home(parent.to_path_buf());
        if candidate.config_path.is_file() {
            read_configured_proxy(&candidate)
        } else {
            None
        }
    });

    let mut cmd = Command::new(&git_bin);
    cmd.arg("-C").arg(repo_dir).args(args).current_dir(&cwd);
    configure_cmd_env(&mut cmd, git_bin.parent(), config_proxy.as_deref());
    cmd.env("LC_ALL", "C");

    let output = cmd.output().map_err(|e| {
        IpcError::with_detail(
            "GIT_SPAWN_ERROR",
            "Failed to execute git binary",
            e.to_string(),
        )
    })?;

    Ok(CliOutput {
        exit_code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

pub fn run_git_checked(repo_dir: &Path, args: &[String]) -> IpcResult<String> {
    let out = run_git_sync(repo_dir, args)?;
    if out.exit_code != 0 {
        let clean_stderr = strip_ansi_escapes(&out.stderr);
        let clean_stdout = strip_ansi_escapes(&out.stdout);
        let detail = if !clean_stderr.trim().is_empty() {
            clean_stderr.trim().to_string()
        } else {
            clean_stdout.trim().to_string()
        };
        return Err(IpcError::git(
            format!("git {} failed", args.first().map(String::as_str).unwrap_or("")),
            detail,
        ));
    }
    Ok(out.stdout)
}

/// Atomically installs the bundled `huma` binary to `~/.local/bin/huma` (mode `0755` on Unix).
pub fn install_bundled_cli_atomic(
    source_path: &Path,
    target_path: &Path,
) -> IpcResult<InstallBundledCliResponse> {
    let src_meta = fs::symlink_metadata(source_path).map_err(|e| {
        IpcError::with_detail(
            "CLI_NOT_FOUND",
            format!("Bundled CLI not found at {}", source_path.display()),
            e.to_string(),
        )
    })?;
    if !src_meta.file_type().is_file() || src_meta.file_type().is_symlink() {
        return Err(IpcError::new(
            "UNSAFE_PATH",
            format!(
                "Bundled CLI at {} must be a real regular file",
                source_path.display()
            ),
        ));
    }

    let bytes = fs::read(source_path).map_err(|e| {
        IpcError::io(
            format!("Failed to read bundled CLI from {}", source_path.display()),
            e,
        )
    })?;
    if bytes.is_empty() {
        return Err(IpcError::new(
            "INVALID_BINARY",
            "Bundled CLI binary is empty",
        ));
    }

    write_bytes_atomic(target_path, &bytes, 0o755)?;

    let cli_version = probe_cli_version(target_path);
    Ok(InstallBundledCliResponse {
        installed: true,
        source_path: source_path.to_string_lossy().into_owned(),
        target_path: target_path.to_string_lossy().into_owned(),
        cli_version,
    })
}

pub fn install_bundled_cli_from_app(
    resource_dir: Option<&Path>,
    target_override: Option<&Path>,
) -> IpcResult<InstallBundledCliResponse> {
    let source = locate_bundled_cli(resource_dir).ok_or_else(|| {
        IpcError::new(
            "CLI_NOT_FOUND",
            "No bundled `huma` CLI binary was found inside the application bundle.",
        )
    })?;
    let target = target_override
        .map(PathBuf::from)
        .unwrap_or_else(default_local_cli_path);
    install_bundled_cli_atomic(&source, &target)
}

pub fn resolve_default_gdrive_client_id(
    runtime_val: Option<&str>,
    compile_time_val: Option<&str>,
) -> Option<String> {
    runtime_val
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| compile_time_val.map(str::trim).filter(|s| !s.is_empty()))
        .map(ToString::to_string)
}

pub fn compute_gdrive_oauth_ready(
    rclone_available: bool,
    gdrive_client_id: Option<&str>,
    default_gdrive_client_id: Option<&str>,
) -> bool {
    rclone_available
        || gdrive_client_id.is_some_and(|s| !s.trim().is_empty())
        || default_gdrive_client_id.is_some_and(|s| !s.trim().is_empty())
}

pub fn check_tool_availability(resource_dir: Option<&Path>) -> ToolAvailabilityResponse {
    let git = find_binary_in_path("git", None).is_some();
    let huma_path = resolve_huma_cli(resource_dir);
    let wrangler = find_binary_in_path("wrangler", None).is_some()
        || find_binary_in_path("bunx", None).is_some()
        || find_binary_in_path("npx", None).is_some();
    let rclone = find_binary_in_path("rclone", None).is_some();
    let env_client_id = std::env::var("HUMA_GDRIVE_CLIENT_ID").ok();
    let runtime_default_client_id = std::env::var("HUMA_DEFAULT_GDRIVE_CLIENT_ID").ok();
    let env_default_client_id = resolve_default_gdrive_client_id(
        runtime_default_client_id.as_deref(),
        option_env!("HUMA_DEFAULT_GDRIVE_CLIENT_ID"),
    );
    let gdrive_oauth_ready = compute_gdrive_oauth_ready(
        rclone,
        env_client_id.as_deref(),
        env_default_client_id.as_deref(),
    );

    ToolAvailabilityResponse {
        git,
        huma_cli: huma_path.as_deref().is_some_and(is_executable_file),
        huma_cli_path: huma_path.map(|p| p.to_string_lossy().into_owned()),
        wrangler,
        rclone,
        gdrive_oauth_ready,
    }
}
