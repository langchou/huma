use crate::config::write_bytes_atomic;
use crate::error::{IpcError, IpcResult};
use crate::paths::{
    build_enriched_path, default_local_cli_path, find_binary_in_path, is_executable_file,
    locate_bundled_cli, resolve_huma_cli, HumaPaths,
};
use crate::types::{InstallBundledCliResponse, ToolAvailabilityResponse};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

#[derive(Debug, Clone)]
pub struct CliOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

fn configure_cmd_env(cmd: &mut Command, extra_bin_dir: Option<&Path>) {
    cmd.env("NO_COLOR", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("PATH", build_enriched_path(extra_bin_dir));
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
    // Fallback: locate the first top-level JSON object or array if stdout has leading noise
    for (idx, ch) in trimmed.char_indices() {
        if ch == '{' || ch == '[' {
            if let Ok(v) = serde_json::from_str::<Value>(&trimmed[idx..]) {
                return Some(v);
            }
        }
    }
    None
}

fn format_cli_error(subcmd: &[String], output: &CliOutput) -> IpcError {
    let stderr = output.stderr.trim();
    let stdout = output.stdout.trim();
    let detail = if !stderr.is_empty() {
        stderr.to_string()
    } else if !stdout.is_empty() {
        stdout.to_string()
    } else {
        format!("exit code {}", output.exit_code)
    };
    let lower = detail.to_ascii_lowercase();
    if lower.contains("not initialized") || lower.contains("run \"huma init\"") {
        return IpcError::with_detail("NOT_INITIALIZED", detail.clone(), detail);
    }
    let summary = format!("huma {} failed", subcmd.join(" "));
    IpcError::cli(
        detail.lines().next().unwrap_or(&summary).trim().to_string(),
        detail,
    )
}

pub fn run_huma_raw(
    paths: &HumaPaths,
    resource_dir: Option<&Path>,
    args: &[String],
    with_json_flag: bool,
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

    let mut cmd = Command::new(&bin);
    cmd.args(&full_args);
    configure_cmd_env(&mut cmd, bin.parent());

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
    tokio::task::spawn_blocking(move || {
        let out = run_huma_raw(&paths, resource_dir.as_deref(), &args, true)?;
        if out.exit_code != 0 {
            return Err(format_cli_error(&args, &out));
        }
        parse_json_stdout(&out.stdout).ok_or_else(|| {
            IpcError::with_detail(
                "PARSE_ERROR",
                format!("huma {} returned invalid JSON output", args.join(" ")),
                out.stdout.chars().take(400).collect::<String>(),
            )
        })
    })
    .await
    .map_err(|e| IpcError::internal(format!("Background CLI task failed: {e}")))?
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
    cmd.arg("--version");
    configure_cmd_env(&mut cmd, cli_path.parent());
    let output = cmd.output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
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
    let mut cmd = Command::new(&git_bin);
    cmd.arg("-C").arg(repo_dir).args(args);
    configure_cmd_env(&mut cmd, git_bin.parent());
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
        let detail = if !out.stderr.trim().is_empty() {
            out.stderr.trim().to_string()
        } else {
            out.stdout.trim().to_string()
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

pub fn check_tool_availability(resource_dir: Option<&Path>) -> ToolAvailabilityResponse {
    let git = find_binary_in_path("git", None).is_some();
    let huma_path = resolve_huma_cli(resource_dir);
    let wrangler = find_binary_in_path("wrangler", None).is_some()
        || find_binary_in_path("bunx", None).is_some()
        || find_binary_in_path("npx", None).is_some();
    let rclone = find_binary_in_path("rclone", None).is_some();

    ToolAvailabilityResponse {
        git,
        huma_cli: huma_path.as_deref().is_some_and(is_executable_file),
        huma_cli_path: huma_path.map(|p| p.to_string_lossy().into_owned()),
        wrangler,
        rclone,
    }
}
