use crate::error::{IpcError, IpcResult};
use std::env;
use std::path::{Path, PathBuf};

pub const HUMA_SCHEMA_VERSION: u32 = 1;
pub const APP_BUNDLE_IDENTIFIER: &str = "dev.huma.menubar";
pub const DEFAULT_GITHUB_REPO: &str = "langchou/huma";

#[derive(Debug, Clone)]
pub struct HumaPaths {
    pub home: PathBuf,
    pub v2_home: PathBuf,
    pub v2_db_path: PathBuf,
    pub v2_sync_log_path: PathBuf,
    pub v2_quota_cache_path: PathBuf,
    pub v2_tailscale_dir: PathBuf,
    pub v2_coalesced_v210_marker_path: PathBuf,
    pub v2_migration_report_path: PathBuf,
    pub config_path: PathBuf,
    pub credentials_path: PathBuf,
    pub device_paths_path: PathBuf,
    pub desktop_prefs_path: PathBuf,
    pub update_cache_path: PathBuf,
    pub daemon_pid_path: PathBuf,
    pub daemon_state_path: PathBuf,
    pub daemon_control_path: PathBuf,
    pub daemon_log_path: PathBuf,
    pub repo_dir: PathBuf,
    pub projects_dir: PathBuf,
}

impl HumaPaths {
    pub fn resolve() -> Self {
        let home = resolve_huma_home(None);
        Self::from_home(home)
    }

    pub fn from_home(home: PathBuf) -> Self {
        let v2_home = home.join("v2");
        let v2_db_path = v2_home.join("index.db");
        let v2_sync_log_path = v2_home.join("sync.log");
        let v2_quota_cache_path = v2_home.join("quota-cache.json");
        let v2_tailscale_dir = v2_home.join("tailscale");
        let v2_coalesced_v210_marker_path = v2_home.join(".coalesced-v210");
        let v2_migration_report_path =
            v2_home.join(huma_core::migrate::MIGRATION_REPORT_FILENAME);
        let repo_dir = home.join("repo");
        let projects_dir = repo_dir.join("projects");
        Self {
            config_path: home.join("config.json"),
            credentials_path: home.join("credentials.json"),
            device_paths_path: home.join("device-paths.json"),
            desktop_prefs_path: home.join("desktop-prefs.json"),
            update_cache_path: home.join("update-cache.json"),
            daemon_pid_path: home.join("daemon.pid"),
            daemon_state_path: home.join("daemon-state.json"),
            daemon_control_path: home.join("daemon-control.json"),
            daemon_log_path: home.join("daemon.log"),
            v2_home,
            v2_db_path,
            v2_sync_log_path,
            v2_quota_cache_path,
            v2_tailscale_dir,
            v2_coalesced_v210_marker_path,
            v2_migration_report_path,
            repo_dir,
            projects_dir,
            home,
        }
    }

    pub fn is_initialized(&self) -> bool {
        self.config_path.is_file() && self.v2_db_path.is_file()
    }

    pub fn v1_repo_exists(&self) -> bool {
        self.repo_dir.is_dir()
    }

    pub fn v2_migrated(&self) -> bool {
        self.v2_migration_report_path.is_file()
    }

    pub fn migration_prompt_needed(&self) -> bool {
        self.v1_repo_exists() && !self.v2_migrated()
    }
}

pub fn user_home_dir() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| {
        env::var_os("HOME")
            .or_else(|| env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."))
    })
}

pub fn harness_home_dir() -> PathBuf {
    if let Ok(override_home) = env::var("HUMA_HARNESS_HOME") {
        let trimmed = override_home.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    user_home_dir()
}

pub fn resolve_huma_home(override_home: Option<&str>) -> PathBuf {
    if let Some(raw) = override_home {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return expand_tilde(trimmed);
        }
    }
    if let Ok(raw) = env::var("HUMA_HOME") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return expand_tilde(trimmed);
        }
    }
    user_home_dir().join(".huma")
}

pub fn expand_tilde(raw: &str) -> PathBuf {
    if raw == "~" {
        return user_home_dir();
    }
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        return user_home_dir().join(rest);
    }
    PathBuf::from(raw)
}

pub fn default_local_cli_path() -> PathBuf {
    #[cfg(windows)]
    {
        user_home_dir().join(".local").join("bin").join("huma.exe")
    }
    #[cfg(not(windows))]
    {
        user_home_dir().join(".local").join("bin").join("huma")
    }
}

/// Validates a single filesystem path segment (project fingerprint, session slug) against traversal
/// and CLI option injection (leading `-`).
pub fn validate_safe_segment(segment: &str, label: &str) -> IpcResult<String> {
    let trimmed = segment.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.starts_with('-')
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('\0')
        || trimmed.contains('\n')
        || trimmed.contains('\r')
    {
        return Err(IpcError::invalid_input(format!(
            "Invalid {label}: \"{segment}\""
        )));
    }
    Ok(trimmed.to_string())
}

/// Validates an arbitrary CLI string option value so it cannot be interpreted as a flag or contain control chars.
pub fn validate_cli_value(value: &str, label: &str) -> IpcResult<String> {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.contains('\0')
        || trimmed.contains('\n')
        || trimmed.contains('\r')
    {
        return Err(IpcError::invalid_input(format!(
            "Invalid {label}: \"{value}\""
        )));
    }
    Ok(trimmed.to_string())
}

/// Validates a git ref / branch / SHA parameter so it cannot be interpreted as a CLI flag.
pub fn validate_git_ref_arg(value: &str, label: &str) -> IpcResult<String> {
    validate_cli_value(value, label)
}

/// Validates a remote name matching `^[a-zA-Z0-9._-]+$` (and not starting with `-`).
pub fn validate_remote_name(name: &str) -> IpcResult<String> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.starts_with('-')
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-')
    {
        return Err(IpcError::invalid_input(format!(
            "Invalid remote name \"{name}\". Use alphanumeric, '.', '_', or '-' (cannot start with '-')."
        )));
    }
    Ok(trimmed.to_string())
}

/// Builds an enriched PATH string so GUI-launched processes find `huma`, `git`, `wrangler`, `rclone`, `bun`.
pub fn build_enriched_path(extra_dir: Option<&Path>) -> String {
    let home = user_home_dir();
    let mut dirs_list: Vec<PathBuf> = Vec::new();
    if let Some(dir) = extra_dir {
        dirs_list.push(dir.to_path_buf());
    }
    dirs_list.push(home.join(".local").join("bin"));
    dirs_list.push(home.join(".bun").join("bin"));
    dirs_list.push(home.join(".huma").join("bin"));
    dirs_list.push(home.join(".cargo").join("bin"));

    // Common Node/runtime global bin shims so Finder-launched apps discover CLI tools
    // (wrangler, gemini, claude, codex, opencode, cline, etc.)
    let optional_user_bins = [
        home.join(".volta").join("bin"),
        home.join(".npm-global").join("bin"),
        home.join(".fnm").join("current").join("bin"),
        home.join(".nodenv").join("shims"),
        home.join(".asdf").join("shims"),
        home.join(".mise").join("shims"),
        #[cfg(target_os = "macos")]
        home.join("Library").join("pnpm"),
        #[cfg(target_os = "linux")]
        home.join(".local").join("share").join("pnpm"),
    ];
    for bin_dir in optional_user_bins {
        if bin_dir.is_dir() {
            dirs_list.push(bin_dir);
        }
    }

    #[cfg(target_os = "macos")]
    {
        dirs_list.push(PathBuf::from("/opt/homebrew/bin"));
        dirs_list.push(PathBuf::from("/opt/homebrew/sbin"));
        dirs_list.push(PathBuf::from("/usr/local/bin"));
        dirs_list.push(PathBuf::from("/usr/bin"));
        dirs_list.push(PathBuf::from("/bin"));
        dirs_list.push(PathBuf::from("/usr/sbin"));
        dirs_list.push(PathBuf::from("/sbin"));
    }
    #[cfg(target_os = "linux")]
    {
        dirs_list.push(PathBuf::from("/usr/local/bin"));
        dirs_list.push(PathBuf::from("/usr/bin"));
        dirs_list.push(PathBuf::from("/bin"));
    }

    if let Some(existing) = env::var_os("PATH") {
        for p in env::split_paths(&existing) {
            if !p.as_os_str().is_empty() {
                dirs_list.push(p);
            }
        }
    }

    let mut deduped: Vec<PathBuf> = Vec::new();
    for dir in dirs_list {
        if !deduped.iter().any(|existing| existing == &dir) {
            deduped.push(dir);
        }
    }

    env::join_paths(deduped)
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|_| env::var("PATH").unwrap_or_default())
}

/// Checks if a file is executable (regular file + executable bit on Unix).
pub fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        (meta.permissions().mode() & 0o111) != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Finds an executable binary on the enriched PATH.
pub fn find_binary_in_path(name: &str, extra_dir: Option<&Path>) -> Option<PathBuf> {
    let path_str = build_enriched_path(extra_dir);
    let candidate_names: Vec<String> = {
        #[cfg(windows)]
        {
            if name.ends_with(".exe") || name.ends_with(".cmd") || name.ends_with(".bat") {
                vec![name.to_string()]
            } else {
                vec![
                    format!("{name}.exe"),
                    format!("{name}.cmd"),
                    format!("{name}.bat"),
                    name.to_string(),
                ]
            }
        }
        #[cfg(not(windows))]
        {
            vec![name.to_string()]
        }
    };

    for dir in env::split_paths(&path_str) {
        for candidate in &candidate_names {
            let full = dir.join(candidate);
            if is_executable_file(&full) {
                return Some(full);
            }
        }
    }
    None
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

pub fn resolve_default_gdrive_client_secret(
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

/// Probes ONLY optional `rclone` + Google Drive OAuth readiness without spawning any external
/// `huma`, `git`, or `wrangler` binary (ADR-3 / ADR-12).
pub fn check_tool_availability() -> crate::types::ToolAvailabilityResponse {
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

    crate::types::ToolAvailabilityResponse {
        git: false,
        huma_cli: true,
        huma_cli_path: Some("in-process".to_string()),
        wrangler: false,
        rclone,
        gdrive_oauth_ready,
    }
}
