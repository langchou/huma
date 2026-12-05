//! Optional `rclone://` [`ObjectStore`] channel via `tokio::process::Command`
//! (`cat`, `rcat`, `copy`, `lsjson`, `deletefile`, `about --json`), gracefully returning
//! [`StorageError::InvalidConfig`] when the `rclone` binary is unavailable.

use crate::stores::{
    normalize_object_key, normalize_prefix, sanitize_error_snippet, slice_range_bytes,
};
use crate::{
    ObjectMeta, ObjectPayload, ObjectStore, ProviderStorageQuota, PutOptions, PutReceipt,
    RemoteKind, StorageError, StorageResult, VerifyReport,
};
use futures_util::stream::{self, StreamExt, TryStreamExt};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

/// Default timeout for single-object `rclone` operations (`put`, `get`, `exists`,
/// `delete`, `about`, `verify`).
pub const RCLONE_SINGLE_OP_TIMEOUT: Duration = Duration::from_secs(90);

/// Default timeout for recursive `rclone lsjson` prefix listings in [`RcloneObjectStore::list_prefix`].
pub const RCLONE_LIST_TIMEOUT: Duration = Duration::from_secs(180);

/// Default timeout for wave batch `rclone copy` uploads/downloads in
/// [`RcloneObjectStore::put_many`] and [`RcloneObjectStore::get_many`] (10 min).
pub const RCLONE_BATCH_COPY_TIMEOUT: Duration = Duration::from_secs(600);

/// Maximum number of unique object keys requested per single-process
/// `rclone copy --files-from-raw` invocation in [`RcloneObjectStore::get_many`].
pub const RCLONE_GET_MANY_BATCH_SIZE: usize = 200;

/// Conservative concurrency cap applied when [`RcloneObjectStore::get_many`] falls back to
/// per-key [`ObjectStore::get`] calls (e.g. if an older `rclone` rejects `--files-from-raw`).
pub const RCLONE_GET_MANY_FALLBACK_MAX_CONCURRENCY: usize = 4;

/// Maximum single-object payload size (256 KiB) routed through streaming `rclone rcat` with
/// [`RCLONE_SINGLE_OP_TIMEOUT`]. Payloads `>= RCLONE_RCAT_MAX_BYTES` use [`RCLONE_BATCH_COPY_TIMEOUT`]
/// and `--drive-chunk-size 8M` in [`RcloneObjectStore::put`], and the staged `rclone copy`
/// path (with retries and pacing flags) in [`RcloneObjectStore::put_many`].
pub const RCLONE_RCAT_MAX_BYTES: usize = 256 * 1024;

/// Default maximum attempts for transient rate-limit (`StorageError::QuotaOrRateLimit`) retries.
pub const RCLONE_RATE_LIMIT_MAX_ATTEMPTS: usize = 4;

/// Default exponential backoff delays between rate-limit retry attempts (`2s`, `5s`, `10s`).
pub const RCLONE_RATE_LIMIT_BACKOFF_DELAYS: [Duration; 3] = [
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(10),
];

/// Backoff delays between transient Unix `ETXTBSY` (`errno 26`, "Text file busy") subprocess
/// spawn retries (up to 6 total attempts: 1 initial attempt + 5 retries).
pub const SPAWN_ETXTBSY_BACKOFF_DELAYS: [Duration; 5] = [
    Duration::from_millis(10),
    Duration::from_millis(20),
    Duration::from_millis(40),
    Duration::from_millis(60),
    Duration::from_millis(80),
];

/// Returns `true` when `err` is Unix `ETXTBSY` (`errno 26`, "Text file busy").
///
/// Uses `raw_os_error() == Some(26)` instead of `ErrorKind::ExecutableFileBusy`
/// (stabilized in Rust 1.83) to stay compatible with workspace MSRV `rust-version = "1.82"`.
pub fn is_executable_file_busy(err: &std::io::Error) -> bool {
    #[cfg(unix)]
    {
        err.raw_os_error() == Some(26)
    }
    #[cfg(not(unix))]
    {
        let _ = err;
        false
    }
}

async fn retry_spawn_on_etxtbsy<T, F>(mut spawn_fn: F) -> std::io::Result<T>
where
    F: FnMut() -> std::io::Result<T>,
{
    let mut attempt = 0usize;
    loop {
        match spawn_fn() {
            Ok(child) => return Ok(child),
            Err(e)
                if is_executable_file_busy(&e) && attempt < SPAWN_ETXTBSY_BACKOFF_DELAYS.len() =>
            {
                let delay = SPAWN_ETXTBSY_BACKOFF_DELAYS[attempt];
                attempt += 1;
                tokio::time::sleep(delay).await;
            }
            Err(e) => return Err(e),
        }
    }
}

/// Spawns `cmd`, retrying up to 6 attempts with short exponential backoff when Unix `execve`
/// transiently returns `ETXTBSY` (e.g. a concurrent thread forked while a freshly written
/// executable's writable FD was still open).
pub async fn spawn_command_retry_etxtbsy(
    cmd: &mut Command,
) -> std::io::Result<tokio::process::Child> {
    retry_spawn_on_etxtbsy(|| cmd.spawn()).await
}

/// Configuration for [`RcloneObjectStore`].
#[derive(Debug, Clone)]
pub struct RcloneConfig {
    pub remote_name: String,
    pub remote_path: String,
    pub rclone_bin: Option<String>,
}

/// Searches explicit override, `HUMA_RCLONE_BIN`, `PATH`, and standard Homebrew/local bin paths
/// for an executable `rclone` binary. Returns `None` if unavailable.
pub fn find_rclone_binary(explicit_bin: Option<&str>) -> Option<PathBuf> {
    if let Some(raw) = explicit_bin {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        return resolve_bin_candidate(trimmed);
    }

    if let Ok(env_bin) = std::env::var("HUMA_RCLONE_BIN") {
        let trimmed = env_bin.trim();
        if !trimmed.is_empty() {
            return resolve_bin_candidate(trimmed);
        }
    }

    resolve_bin_candidate("rclone")
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn resolve_bin_candidate(candidate: &str) -> Option<PathBuf> {
    let p = PathBuf::from(candidate);
    if candidate.contains('/') || candidate.contains('\\') {
        return is_executable_file(&p).then_some(p);
    }

    let mut search_dirs: Vec<PathBuf> = Vec::new();
    if let Some(path_os) = std::env::var_os("PATH") {
        search_dirs.extend(std::env::split_paths(&path_os));
    }
    if let Some(home) = dirs::home_dir() {
        search_dirs.push(home.join(".local").join("bin"));
    }
    #[cfg(target_os = "macos")]
    {
        search_dirs.push(PathBuf::from("/opt/homebrew/bin"));
        search_dirs.push(PathBuf::from("/usr/local/bin"));
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        search_dirs.push(PathBuf::from("/usr/local/bin"));
        search_dirs.push(PathBuf::from("/usr/bin"));
    }

    let exts: &[&str] = if cfg!(windows) {
        &[".exe", ".cmd", ".bat", ""]
    } else {
        &[""]
    };

    for dir in search_dirs {
        for ext in exts {
            let full = dir.join(format!("{candidate}{ext}"));
            if is_executable_file(&full) {
                return Some(full);
            }
        }
    }
    None
}

#[derive(Debug, Deserialize)]
struct RcloneLsJsonEntry {
    #[serde(rename = "Path")]
    path: String,
    #[serde(rename = "Size", default)]
    size: i64,
    #[serde(rename = "ModTime", default)]
    mod_time: Option<String>,
    #[serde(rename = "IsDir", default)]
    is_dir: bool,
}

#[derive(Debug, Deserialize)]
struct RcloneAboutJson {
    #[serde(default)]
    total: Option<serde_json::Value>,
    #[serde(default)]
    used: Option<serde_json::Value>,
    #[serde(default)]
    free: Option<serde_json::Value>,
    #[serde(default)]
    trashed: Option<serde_json::Value>,
    #[serde(default)]
    other: Option<serde_json::Value>,
}

fn parse_u64_val(val: Option<&serde_json::Value>) -> Option<u64> {
    match val? {
        serde_json::Value::Number(n) => n.as_u64(),
        serde_json::Value::String(s) => s.trim().parse::<u64>().ok(),
        _ => None,
    }
}

/// Parses `rclone about <remote>: --json` output into a normalized [`ProviderStorageQuota`],
/// accurately preserving 30 TB paid Google Drive plans and unlimited Google Workspace accounts.
pub fn parse_rclone_about_json(raw_stdout: &str) -> Option<ProviderStorageQuota> {
    let trimmed = raw_stdout.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parsed: RcloneAboutJson = serde_json::from_str(trimmed).ok()?;
    let total = parse_u64_val(parsed.total.as_ref());
    let used = parse_u64_val(parsed.used.as_ref());
    let free = parse_u64_val(parsed.free.as_ref());
    let trashed = parse_u64_val(parsed.trashed.as_ref());
    let other = parse_u64_val(parsed.other.as_ref());

    if let Some(total_bytes) = total.filter(|&t| t > 0) {
        return Some(ProviderStorageQuota {
            total_bytes: Some(total_bytes),
            used_bytes: used,
            free_bytes: free.or_else(|| used.map(|u| total_bytes.saturating_sub(u))),
            trashed_bytes: trashed,
            unlimited: false,
            source: "rclone-about".to_string(),
        });
    }

    if used.is_some() || free.is_some() || trashed.is_some() || other.is_some() {
        return Some(ProviderStorageQuota {
            total_bytes: None,
            used_bytes: used,
            free_bytes: free,
            trashed_bytes: trashed,
            unlimited: true,
            source: "rclone-about".to_string(),
        });
    }

    None
}

fn strip_rclone_timestamp(line: &str) -> &str {
    let bytes = line.as_bytes();
    // Matches rclone's standard `YYYY/MM/DD HH:MM:SS ` prefix (20 ASCII bytes).
    if bytes.len() >= 20
        && bytes[4] == b'/'
        && bytes[7] == b'/'
        && bytes[10] == b' '
        && bytes[13] == b':'
        && bytes[16] == b':'
        && bytes[19] == b' '
    {
        line[20..].trim_start()
    } else {
        line
    }
}

fn is_rclone_priority_error_line(stripped: &str) -> bool {
    stripped.contains("ERROR")
        || stripped.contains("CRITICAL")
        || stripped.contains("FATAL")
        || stripped.contains("Failed")
        || stripped.contains("failed to")
}

fn is_rclone_notice_line(stripped: &str) -> bool {
    stripped.starts_with("NOTICE:")
        || stripped.starts_with("NOTICE :")
        || stripped.starts_with("INFO  :")
        || stripped.starts_with("INFO:")
        || (!is_rclone_priority_error_line(stripped) && stripped.contains("NOTICE:"))
}

/// Extracts the real root-cause error from `rclone` stderr, prioritizing `ERROR` / `Failed` lines
/// and stripping noisy `NOTICE:` banners (such as Google Drive's shared `client_id` deprecation
/// warning) before truncating via [`sanitize_error_snippet`].
pub fn extract_rclone_error(stderr: &str) -> String {
    let mut priority_lines: Vec<&str> = Vec::new();
    let mut other_lines: Vec<&str> = Vec::new();

    for raw_line in stderr.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let stripped = strip_rclone_timestamp(trimmed);
        if is_rclone_notice_line(stripped) {
            continue;
        }
        if is_rclone_priority_error_line(stripped) {
            if !priority_lines.contains(&stripped) {
                priority_lines.push(stripped);
            }
        } else if !other_lines.contains(&stripped) {
            other_lines.push(stripped);
        }
    }

    if !priority_lines.is_empty() {
        return sanitize_error_snippet(&priority_lines.join(" | "));
    }
    if !other_lines.is_empty() {
        return sanitize_error_snippet(&other_lines.join(" | "));
    }
    sanitize_error_snippet(stderr)
}

fn classify_rclone_error(context: &str, stderr: &str) -> StorageError {
    let detail = extract_rclone_error(stderr);
    let lower = detail.to_ascii_lowercase();
    if lower.contains("ratelimit")
        || lower.contains("rate limit")
        || lower.contains("quotaexceeded")
        || lower.contains("quota exceeded")
        || lower.contains("too many requests")
        || lower.contains("error 429")
    {
        StorageError::QuotaOrRateLimit(format!("{context}: {detail}"))
    } else if lower.contains("invalid_grant")
        || lower.contains("token expired")
        || lower.contains("couldn't fetch token")
        || lower.contains("error 401")
        || lower.contains("unauthorized")
    {
        StorageError::Auth(format!("{context}: {detail}"))
    } else {
        StorageError::Transport(format!("{context}: {detail}"))
    }
}

/// Optional `rclone://` [`ObjectStore`] backed by `tokio::process::Command`.
#[derive(Debug, Clone)]
pub struct RcloneObjectStore {
    bin: PathBuf,
    remote_name: String,
    remote_path: String,
    single_op_timeout: Duration,
    list_timeout: Duration,
    batch_copy_timeout: Duration,
    get_many_batch_size: usize,
    rate_limit_max_attempts: usize,
    rate_limit_backoff: Vec<Duration>,
}

impl RcloneObjectStore {
    /// Creates an [`RcloneObjectStore`], validating that `rclone` is installed and executable.
    /// Gracefully returns [`StorageError::InvalidConfig`] if `rclone` is not available.
    pub fn new(config: RcloneConfig) -> StorageResult<Self> {
        let remote_name = config.remote_name.trim().trim_end_matches(':').to_string();
        if remote_name.is_empty()
            || remote_name.starts_with('-')
            || remote_name.contains('/')
            || remote_name.contains('\\')
            || remote_name == "."
            || remote_name == ".."
            || remote_name.bytes().any(|b| b < 0x20 || b == 0x7f)
        {
            return Err(StorageError::InvalidConfig(format!(
                "invalid rclone remote_name '{}'",
                config.remote_name
            )));
        }

        let bin = find_rclone_binary(config.rclone_bin.as_deref()).ok_or_else(|| {
            StorageError::InvalidConfig(
                "rclone binary is not installed or not executable; install rclone or use a native s3://, r2://, webdav://, or gdrive:// remote".to_string(),
            )
        })?;

        Ok(Self {
            bin,
            remote_name,
            remote_path: config.remote_path.trim_matches('/').to_string(),
            single_op_timeout: RCLONE_SINGLE_OP_TIMEOUT,
            list_timeout: RCLONE_LIST_TIMEOUT,
            batch_copy_timeout: RCLONE_BATCH_COPY_TIMEOUT,
            get_many_batch_size: RCLONE_GET_MANY_BATCH_SIZE,
            rate_limit_max_attempts: RCLONE_RATE_LIMIT_MAX_ATTEMPTS,
            rate_limit_backoff: RCLONE_RATE_LIMIT_BACKOFF_DELAYS.to_vec(),
        })
    }

    /// Overrides the maximum number of unique keys fetched per `rclone copy --files-from-raw`
    /// batch invocation in [`ObjectStore::get_many`].
    pub fn with_get_many_batch_size(mut self, batch_size: usize) -> Self {
        self.get_many_batch_size = batch_size.max(1);
        self
    }

    /// Overrides subprocess execution timeouts (useful for tuning or deterministic timeout tests).
    pub fn with_timeouts(mut self, single_op: Duration, batch_copy: Duration) -> Self {
        self.single_op_timeout = single_op;
        self.list_timeout = single_op;
        self.batch_copy_timeout = batch_copy;
        self
    }

    /// Overrides the subprocess timeout dedicated to [`ObjectStore::list_prefix`].
    pub fn with_list_timeout(mut self, list_timeout: Duration) -> Self {
        self.list_timeout = list_timeout;
        self
    }

    /// Overrides automatic rate-limit retry attempts and inter-attempt backoff schedule
    /// (useful for tuning or fast deterministic tests).
    pub fn with_rate_limit_backoff(mut self, max_attempts: usize, delays: Vec<Duration>) -> Self {
        self.rate_limit_max_attempts = max_attempts.max(1);
        self.rate_limit_backoff = delays;
        self
    }

    async fn retry_on_rate_limit<T, F, Fut>(&self, mut op: F) -> StorageResult<T>
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = StorageResult<T>>,
    {
        let max_attempts = self.rate_limit_max_attempts.max(1);
        let mut attempt = 0usize;
        loop {
            match op().await {
                Ok(val) => return Ok(val),
                Err(StorageError::QuotaOrRateLimit(_)) if attempt + 1 < max_attempts => {
                    let delay = self
                        .rate_limit_backoff
                        .get(attempt)
                        .or_else(|| self.rate_limit_backoff.last())
                        .copied()
                        .unwrap_or(Duration::ZERO);
                    attempt += 1;
                    if !delay.is_zero() {
                        tokio::time::sleep(delay).await;
                    }
                }
                Err(err) => return Err(err),
            }
        }
    }

    fn target(&self, sub_path: &str) -> String {
        let clean = sub_path.trim_matches('/');
        match (self.remote_path.is_empty(), clean.is_empty()) {
            (true, true) => format!("{}:", self.remote_name),
            (true, false) => format!("{}:{clean}", self.remote_name),
            (false, true) => format!("{}:{}", self.remote_name, self.remote_path),
            (false, false) => format!("{}:{}/{clean}", self.remote_name, self.remote_path),
        }
    }

    async fn run_args(&self, args: &[&str]) -> StorageResult<std::process::Output> {
        let label = args.first().copied().unwrap_or("command");
        self.run_args_with_timeout(args.iter().copied(), self.single_op_timeout, label)
            .await
    }

    async fn run_args_with_timeout<I, S>(
        &self,
        args: I,
        timeout: Duration,
        label: &str,
    ) -> StorageResult<std::process::Output>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let mut cmd = Command::new(&self.bin);
        cmd.args(args)
            .env("NO_COLOR", "1")
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        crate::proxy::apply_proxy_env_to_tokio_command(&mut cmd, None, false);
        let child = spawn_command_retry_etxtbsy(&mut cmd).await.map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                StorageError::InvalidConfig(format!(
                    "rclone binary '{}' not found: {e}",
                    self.bin.display()
                ))
            } else {
                StorageError::Transport(format!("failed spawning rclone {label}: {e}"))
            }
        })?;

        match tokio::time::timeout(timeout, child.wait_with_output()).await {
            Ok(Ok(output)) => Ok(output),
            Ok(Err(e)) => Err(StorageError::Transport(format!(
                "rclone {label} wait failed: {e}"
            ))),
            Err(_) => Err(StorageError::Transport(format!(
                "rclone {label} timed out after {}s",
                timeout.as_secs()
            ))),
        }
    }
}

fn validate_rclone_relative_key(key: &str) -> StorageResult<String> {
    if key.starts_with('/') || Path::new(key).is_absolute() {
        return Err(StorageError::InvalidConfig(format!(
            "object key '{key}' must be a relative path"
        )));
    }
    let norm = normalize_object_key(key)?;
    let norm_path = Path::new(&norm);
    if norm_path.is_absolute()
        || !norm_path
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
    {
        return Err(StorageError::InvalidConfig(format!(
            "object key '{key}' contains unsafe path components"
        )));
    }
    Ok(norm)
}

fn is_rclone_unsupported_flag_error(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("unknown flag")
        || lower.contains("unknown shorthand flag")
        || lower.contains("flag provided but not defined")
        || lower.contains("unrecognized flag")
        || lower.contains("unrecognized option")
        || lower.contains("unsupported flag")
        || (lower.contains("files-from-raw")
            && (lower.contains("unknown")
                || lower.contains("unsupported")
                || lower.contains("invalid")
                || lower.contains("unrecognized")))
}

fn is_rclone_not_found(code: Option<i32>, stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("ratelimit")
        || lower.contains("rate limit")
        || lower.contains("quotaexceeded")
        || lower.contains("quota exceeded")
        || lower.contains("too many requests")
        || lower.contains("error 429")
        || lower.contains("invalid_grant")
        || lower.contains("token expired")
        || lower.contains("error 401")
        || lower.contains("unauthorized")
    {
        return false;
    }
    if matches!(code, Some(3) | Some(4)) {
        return true;
    }
    lower.contains("not found")
        || lower.contains("directory not found")
        || lower.contains("object not found")
        || lower.contains("doesn't exist")
}

#[async_trait::async_trait]
impl ObjectStore for RcloneObjectStore {
    fn kind(&self) -> RemoteKind {
        RemoteKind::Rclone
    }

    fn supports_conditional_put(&self) -> bool {
        false
    }

    async fn verify(&self) -> StorageResult<VerifyReport> {
        let start = Instant::now();
        let ver = self.run_args(&["version"]).await?;
        if !ver.status.success() {
            let stderr = String::from_utf8_lossy(&ver.stderr);
            return Ok(VerifyReport {
                ok: false,
                kind: RemoteKind::Rclone,
                latency_ms: start.elapsed().as_millis() as u64,
                supports_conditional_put: false,
                details: Some(format!(
                    "rclone version failed: {}",
                    extract_rclone_error(&stderr)
                )),
            });
        }

        let list = self.run_args(&["listremotes"]).await?;
        if !list.status.success() {
            let stderr = String::from_utf8_lossy(&list.stderr);
            return Ok(VerifyReport {
                ok: false,
                kind: RemoteKind::Rclone,
                latency_ms: start.elapsed().as_millis() as u64,
                supports_conditional_put: false,
                details: Some(format!(
                    "rclone listremotes failed: {}",
                    extract_rclone_error(&stderr)
                )),
            });
        }

        let stdout = String::from_utf8_lossy(&list.stdout);
        let configured: Vec<&str> = stdout
            .lines()
            .map(|l| l.trim().trim_end_matches(':'))
            .filter(|l| !l.is_empty())
            .collect();

        if !configured.contains(&self.remote_name.as_str()) {
            return Ok(VerifyReport {
                ok: false,
                kind: RemoteKind::Rclone,
                latency_ms: start.elapsed().as_millis() as u64,
                supports_conditional_put: false,
                details: Some(format!(
                    "rclone remote '{}' is not configured (available: {})",
                    self.remote_name,
                    configured.join(", ")
                )),
            });
        }

        Ok(VerifyReport {
            ok: true,
            kind: RemoteKind::Rclone,
            latency_ms: start.elapsed().as_millis() as u64,
            supports_conditional_put: false,
            details: Some(format!("rclone remote '{}:' verified.", self.remote_name)),
        })
    }

    async fn get(&self, key: &str) -> StorageResult<Option<ObjectPayload>> {
        let norm = normalize_object_key(key)?;
        let target = self.target(&norm);
        self.retry_on_rate_limit(|| async {
            let out = self
                .run_args(&["cat", "--log-level", "ERROR", "--", &target])
                .await?;
            if out.status.success() {
                return Ok(Some(ObjectPayload {
                    bytes: out.stdout,
                    etag: None,
                    content_type: None,
                    last_modified: None,
                }));
            }
            let stderr = String::from_utf8_lossy(&out.stderr);
            if is_rclone_not_found(out.status.code(), &stderr) {
                return Ok(None);
            }
            Err(classify_rclone_error(
                &format!("rclone cat '{target}' failed"),
                &stderr,
            ))
        })
        .await
    }

    async fn get_many(
        &self,
        keys: &[String],
        concurrency: usize,
    ) -> StorageResult<HashMap<String, Option<ObjectPayload>>> {
        if keys.is_empty() {
            return Ok(HashMap::new());
        }

        // Validate and deduplicate every key up front (before creating temp dirs or spawning rclone).
        let mut orig_to_norm: Vec<(String, String)> = Vec::with_capacity(keys.len());
        let mut seen_orig: HashSet<&str> = HashSet::with_capacity(keys.len());
        let mut unique_norms: Vec<String> = Vec::with_capacity(keys.len());
        let mut seen_norms: HashSet<String> = HashSet::with_capacity(keys.len());
        let mut all_identity = true;

        for key in keys {
            let norm = validate_rclone_relative_key(key)?;
            if norm != *key {
                all_identity = false;
            }
            if seen_norms.insert(norm.clone()) {
                unique_norms.push(norm.clone());
            }
            if seen_orig.insert(key.as_str()) {
                orig_to_norm.push((key.clone(), norm));
            }
        }

        // Single unique object -> delegate directly to `self.get` (zero temp dir overhead).
        if unique_norms.len() == 1 {
            let single_norm = &unique_norms[0];
            let payload = self.get(single_norm).await?;
            if all_identity {
                let mut out = HashMap::with_capacity(1);
                out.insert(single_norm.clone(), payload);
                return Ok(out);
            }
            let mut out = HashMap::with_capacity(orig_to_norm.len());
            for (orig, _) in orig_to_norm {
                out.insert(orig, payload.clone());
            }
            return Ok(out);
        }

        enum BatchCopyOutcome {
            Completed,
            UnsupportedFlag,
        }

        let batch_size = self.get_many_batch_size.max(1);
        let fallback_concurrency = concurrency.clamp(1, RCLONE_GET_MANY_FALLBACK_MAX_CONCURRENCY);
        let remote_root = self.target("");
        let mut fetched_by_norm: HashMap<String, Option<ObjectPayload>> =
            HashMap::with_capacity(unique_norms.len());

        let mut batch_start = 0usize;
        while batch_start < unique_norms.len() {
            let batch_end = (batch_start + batch_size).min(unique_norms.len());
            let batch_keys = &unique_norms[batch_start..batch_end];

            if batch_keys.len() == 1 {
                let norm = &batch_keys[0];
                let payload = self.get(norm).await?;
                fetched_by_norm.insert(norm.clone(), payload);
                batch_start = batch_end;
                continue;
            }

            let mut list_body = batch_keys.join("\n");
            list_body.push('\n');

            // Create parent temp dir holding BOTH the `--files-from-raw` manifest (outside the
            // destination dir so it can never collide with downloaded objects) and `staging/`.
            let (work_dir, list_path, staging_dir) =
                tokio::task::spawn_blocking(move || -> StorageResult<_> {
                    let work_dir = tempfile::tempdir()?;
                    let list_path = work_dir.path().join("files-from-raw.txt");
                    let staging_dir = work_dir.path().join("staging");
                    std::fs::create_dir(&staging_dir)?;
                    std::fs::write(&list_path, list_body.as_bytes())?;
                    Ok((work_dir, list_path, staging_dir))
                })
                .await
                .map_err(|e| {
                    StorageError::Transport(format!("failed staging rclone copy-get batch: {e}"))
                })??;

            let args: [&OsStr; 24] = [
                OsStr::new("copy"),
                OsStr::new("--files-from-raw"),
                list_path.as_os_str(),
                OsStr::new("--transfers"),
                OsStr::new("8"),
                OsStr::new("--checkers"),
                OsStr::new("8"),
                OsStr::new("--no-traverse"),
                OsStr::new("--fast-list"),
                OsStr::new("--retries"),
                OsStr::new("5"),
                OsStr::new("--retries-sleep"),
                OsStr::new("3s"),
                OsStr::new("--low-level-retries"),
                OsStr::new("10"),
                OsStr::new("--drive-pacer-min-sleep"),
                OsStr::new("100ms"),
                OsStr::new("--drive-pacer-burst"),
                OsStr::new("200"),
                OsStr::new("--log-level"),
                OsStr::new("ERROR"),
                OsStr::new("--"),
                OsStr::new(&remote_root),
                staging_dir.as_os_str(),
            ];

            // Keep `work_dir` (manifest + staging dir) alive across rate-limit retries.
            let copy_res = self
                .retry_on_rate_limit(|| async {
                    let out = self
                        .run_args_with_timeout(args, self.batch_copy_timeout, "copy-get")
                        .await?;
                    if out.status.success() {
                        return Ok(BatchCopyOutcome::Completed);
                    }
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    if is_rclone_not_found(out.status.code(), &stderr) {
                        return Ok(BatchCopyOutcome::Completed);
                    }
                    let err = classify_rclone_error(
                        &format!("rclone copy from '{remote_root}' failed"),
                        &stderr,
                    );
                    if !matches!(
                        err,
                        StorageError::Auth(_) | StorageError::QuotaOrRateLimit(_)
                    ) && is_rclone_unsupported_flag_error(&stderr)
                    {
                        return Ok(BatchCopyOutcome::UnsupportedFlag);
                    }
                    Err(err)
                })
                .await;

            match copy_res {
                Err(err) => {
                    drop(work_dir);
                    return Err(err);
                }
                Ok(BatchCopyOutcome::UnsupportedFlag) => {
                    drop(work_dir);
                    let remaining: Vec<String> = unique_norms[batch_start..].to_vec();
                    let fallback_pairs: Vec<(String, Option<ObjectPayload>)> =
                        stream::iter(remaining)
                            .map(|norm| async move {
                                let payload = self.get(&norm).await?;
                                Ok::<(String, Option<ObjectPayload>), StorageError>((norm, payload))
                            })
                            .buffer_unordered(fallback_concurrency)
                            .try_collect()
                            .await?;
                    fetched_by_norm.extend(fallback_pairs);
                    break;
                }
                Ok(BatchCopyOutcome::Completed) => {
                    let batch_owned: Vec<String> = batch_keys.to_vec();
                    let read_pairs = tokio::task::spawn_blocking(
                        move || -> StorageResult<Vec<(String, Option<ObjectPayload>)>> {
                            let _keep_alive = work_dir;
                            let mut pairs = Vec::with_capacity(batch_owned.len());
                            for norm in batch_owned {
                                let path = staging_dir.join(&norm);
                                let payload = match std::fs::metadata(&path) {
                                    Ok(meta) if meta.is_file() => {
                                        let bytes = std::fs::read(&path)?;
                                        Some(ObjectPayload {
                                            bytes,
                                            etag: None,
                                            content_type: None,
                                            last_modified: None,
                                        })
                                    }
                                    Ok(_) => None,
                                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                                    Err(e) => return Err(StorageError::Io(e)),
                                };
                                pairs.push((norm, payload));
                            }
                            Ok(pairs)
                        },
                    )
                    .await
                    .map_err(|e| {
                        StorageError::Transport(format!(
                            "failed reading rclone copy-get staged objects: {e}"
                        ))
                    })??;
                    fetched_by_norm.extend(read_pairs);
                }
            }

            batch_start = batch_end;
        }

        if all_identity {
            return Ok(fetched_by_norm);
        }

        let mut out = HashMap::with_capacity(orig_to_norm.len());
        for (orig, norm) in orig_to_norm {
            let payload = fetched_by_norm.get(&norm).cloned().flatten();
            out.insert(orig, payload);
        }
        Ok(out)
    }

    async fn get_range(
        &self,
        key: &str,
        offset: u64,
        length: u64,
    ) -> StorageResult<Option<Vec<u8>>> {
        let norm = normalize_object_key(key)?;
        if length == 0 {
            return if self.exists(&norm).await? {
                Ok(Some(Vec::new()))
            } else {
                Ok(None)
            };
        }
        let target = self.target(&norm);
        let offset_str = offset.to_string();
        let count_str = length.to_string();
        let range_res = self
            .retry_on_rate_limit(|| async {
                let out = self
                    .run_args(&[
                        "cat",
                        "--offset",
                        &offset_str,
                        "--count",
                        &count_str,
                        "--log-level",
                        "ERROR",
                        "--",
                        &target,
                    ])
                    .await?;
                if out.status.success() {
                    return Ok(Some(out.stdout));
                }
                let stderr = String::from_utf8_lossy(&out.stderr);
                if is_rclone_not_found(out.status.code(), &stderr) {
                    return Ok(None);
                }
                Err(classify_rclone_error(
                    &format!("rclone cat --offset {offset} --count {length} '{target}' failed"),
                    &stderr,
                ))
            })
            .await;

        match range_res {
            Ok(bytes) => Ok(bytes),
            Err(err @ (StorageError::Auth(_) | StorageError::QuotaOrRateLimit(_))) => Err(err),
            Err(_) => {
                // Gracefully fall back to full `get` + in-memory slice if backend/rclone rejected range flags.
                match self.get(&norm).await? {
                    Some(payload) => Ok(Some(slice_range_bytes(&payload.bytes, offset, length)?)),
                    None => Ok(None),
                }
            }
        }
    }

    async fn put(&self, key: &str, bytes: Vec<u8>, opts: PutOptions) -> StorageResult<PutReceipt> {
        let norm = normalize_object_key(key)?;
        if opts.if_none_match && self.exists(&norm).await? {
            return Err(StorageError::PreconditionFailed { key: norm });
        }

        let target = self.target(&norm);
        let bytes_written = bytes.len() as u64;
        let bytes_ref = bytes.as_slice();
        let is_large = bytes.len() >= RCLONE_RCAT_MAX_BYTES;
        let timeout = if is_large {
            self.batch_copy_timeout
        } else {
            self.single_op_timeout
        };
        let rcat_args: Vec<&str> = if is_large {
            vec![
                "rcat",
                "--drive-chunk-size",
                "8M",
                "--log-level",
                "ERROR",
                "--",
                &target,
            ]
        } else {
            vec!["rcat", "--log-level", "ERROR", "--", &target]
        };

        self.retry_on_rate_limit(|| async {
            let mut cmd = Command::new(&self.bin);
            cmd.args(&rcat_args)
                .env("NO_COLOR", "1")
                .kill_on_drop(true)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            crate::proxy::apply_proxy_env_to_tokio_command(&mut cmd, None, false);
            let mut child = spawn_command_retry_etxtbsy(&mut cmd).await.map_err(|e| {
                StorageError::Transport(format!("failed spawning rclone rcat: {e}"))
            })?;

            let out = tokio::time::timeout(timeout, async {
                if let Some(mut stdin) = child.stdin.take() {
                    match stdin.write_all(bytes_ref).await {
                        Ok(()) => {}
                        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => {}
                        Err(e) => return Err(StorageError::Io(e)),
                    }
                    match stdin.shutdown().await {
                        Ok(()) => {}
                        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => {}
                        Err(e) => return Err(StorageError::Io(e)),
                    }
                }
                child
                    .wait_with_output()
                    .await
                    .map_err(|e| StorageError::Transport(format!("rclone rcat wait failed: {e}")))
            })
            .await
            .map_err(|_| {
                StorageError::Transport(format!(
                    "rclone rcat '{target}' timed out after {}s",
                    timeout.as_secs()
                ))
            })??;

            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr);
                return Err(classify_rclone_error(
                    &format!("rclone rcat '{target}' failed"),
                    &stderr,
                ));
            }

            Ok(())
        })
        .await?;

        Ok(PutReceipt {
            key: norm,
            etag: None,
            bytes_written,
            created: true,
        })
    }

    async fn put_many(
        &self,
        items: Vec<(String, Vec<u8>, PutOptions)>,
        _concurrency: usize,
    ) -> StorageResult<Vec<PutReceipt>> {
        if items.is_empty() {
            return Ok(Vec::new());
        }
        if items.len() == 1 && items[0].1.len() < RCLONE_RCAT_MAX_BYTES {
            let (key, bytes, opts) = items.into_iter().next().expect("items has 1 element");
            let receipt = self.put(&key, bytes, opts).await?;
            return Ok(vec![receipt]);
        }

        let mut validated: Vec<(String, Vec<u8>)> = Vec::with_capacity(items.len());
        for (key, bytes, opts) in items {
            let norm = validate_rclone_relative_key(&key)?;
            if opts.if_none_match && self.exists(&norm).await? {
                return Err(StorageError::PreconditionFailed { key: norm });
            }
            validated.push((norm, bytes));
        }

        let (temp_dir, receipts) = tokio::task::spawn_blocking(move || -> StorageResult<_> {
            let temp_dir = tempfile::tempdir()?;
            let mut receipts = Vec::with_capacity(validated.len());
            for (norm, bytes) in validated {
                let dest = temp_dir.path().join(&norm);
                if let Some(parent) = dest.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let bytes_written = bytes.len() as u64;
                std::fs::write(&dest, &bytes)?;
                receipts.push(PutReceipt {
                    key: norm,
                    etag: None,
                    bytes_written,
                    created: true,
                });
            }
            Ok((temp_dir, receipts))
        })
        .await
        .map_err(|e| StorageError::Transport(format!("failed staging rclone copy wave: {e}")))??;

        let remote_root = self.target("");
        let staging_os = temp_dir.path().as_os_str();
        let args: [&OsStr; 23] = [
            OsStr::new("copy"),
            OsStr::new("--transfers"),
            OsStr::new("8"),
            OsStr::new("--checkers"),
            OsStr::new("8"),
            OsStr::new("--no-traverse"),
            OsStr::new("--no-check-dest"),
            OsStr::new("--fast-list"),
            OsStr::new("--retries"),
            OsStr::new("5"),
            OsStr::new("--retries-sleep"),
            OsStr::new("3s"),
            OsStr::new("--low-level-retries"),
            OsStr::new("10"),
            OsStr::new("--drive-pacer-min-sleep"),
            OsStr::new("100ms"),
            OsStr::new("--drive-chunk-size"),
            OsStr::new("8M"),
            OsStr::new("--log-level"),
            OsStr::new("ERROR"),
            OsStr::new("--"),
            staging_os,
            OsStr::new(&remote_root),
        ];

        // Keep staged `temp_dir` alive across rate-limit retries; drop only after all attempts complete.
        let copy_res = self
            .retry_on_rate_limit(|| async {
                let out = self
                    .run_args_with_timeout(args, self.batch_copy_timeout, "copy")
                    .await?;
                if !out.status.success() {
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    return Err(classify_rclone_error(
                        &format!("rclone copy to '{remote_root}' failed"),
                        &stderr,
                    ));
                }
                Ok(())
            })
            .await;

        drop(temp_dir);
        copy_res?;

        Ok(receipts)
    }

    async fn exists(&self, key: &str) -> StorageResult<bool> {
        let norm = normalize_object_key(key)?;
        let target = self.target(&norm);
        self.retry_on_rate_limit(|| async {
            let out = self
                .run_args(&["lsjson", "--stat", "--log-level", "ERROR", "--", &target])
                .await?;
            if out.status.success() {
                return Ok(true);
            }
            let stderr = String::from_utf8_lossy(&out.stderr);
            if is_rclone_not_found(out.status.code(), &stderr) {
                return Ok(false);
            }
            Err(classify_rclone_error(
                &format!("rclone lsjson --stat '{target}' failed"),
                &stderr,
            ))
        })
        .await
    }

    async fn list_prefix(&self, prefix: &str) -> StorageResult<Vec<ObjectMeta>> {
        let norm_prefix = normalize_prefix(prefix)?;
        let list_dir = if norm_prefix.is_empty() {
            ""
        } else if let Some(dir) = norm_prefix.strip_suffix('/') {
            dir
        } else if let Some((parent, _)) = norm_prefix.rsplit_once('/') {
            parent
        } else {
            ""
        };
        let target = self.target(list_dir);
        let stdout_opt = self
            .retry_on_rate_limit(|| async {
                let out = self
                    .run_args_with_timeout(
                        [
                            "lsjson",
                            "--recursive",
                            "--files-only",
                            "--fast-list",
                            "--log-level",
                            "ERROR",
                            "--",
                            target.as_str(),
                        ],
                        self.list_timeout,
                        "lsjson",
                    )
                    .await?;
                if out.status.success() {
                    return Ok(Some(out.stdout));
                }
                let stderr = String::from_utf8_lossy(&out.stderr);
                if is_rclone_not_found(out.status.code(), &stderr) {
                    return Ok(None);
                }
                Err(classify_rclone_error(
                    &format!("rclone lsjson '{target}' failed"),
                    &stderr,
                ))
            })
            .await?;

        let Some(stdout) = stdout_opt else {
            return Ok(Vec::new());
        };

        let entries: Vec<RcloneLsJsonEntry> = serde_json::from_slice(&stdout)?;
        let mut results: Vec<ObjectMeta> = entries
            .into_iter()
            .filter(|e| !e.is_dir)
            .filter_map(|e| {
                let rel = e.path.trim_matches('/');
                let key = if list_dir.is_empty() {
                    rel.to_string()
                } else if rel.is_empty() {
                    list_dir.to_string()
                } else {
                    format!("{list_dir}/{rel}")
                };
                if key.starts_with(&norm_prefix) {
                    Some(ObjectMeta {
                        key,
                        size_bytes: e.size.max(0) as u64,
                        etag: None,
                        last_modified: e.mod_time,
                    })
                } else {
                    None
                }
            })
            .collect();
        results.sort_by(|a, b| a.key.cmp(&b.key));
        Ok(results)
    }

    async fn delete(&self, key: &str) -> StorageResult<()> {
        let norm = normalize_object_key(key)?;
        let target = self.target(&norm);
        self.retry_on_rate_limit(|| async {
            let out = self
                .run_args(&["deletefile", "--log-level", "ERROR", "--", &target])
                .await?;
            if out.status.success() {
                return Ok(());
            }
            let stderr = String::from_utf8_lossy(&out.stderr);
            if is_rclone_not_found(out.status.code(), &stderr) {
                return Ok(());
            }
            Err(classify_rclone_error(
                &format!("rclone deletefile '{target}' failed"),
                &stderr,
            ))
        })
        .await
    }

    async fn storage_quota(&self) -> StorageResult<Option<ProviderStorageQuota>> {
        let root_remote = format!("{}:", self.remote_name);
        let out = self
            .run_args(&["about", "--json", "--log-level", "ERROR", "--", &root_remote])
            .await?;
        if !out.status.success() {
            return Ok(None);
        }
        let stdout = String::from_utf8_lossy(&out.stdout);
        Ok(parse_rclone_about_json(&stdout))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn write_fake_executable(path: &Path, content: &str) {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;

        let mut tmp_os = path.as_os_str().to_os_string();
        tmp_os.push(".tmp");
        let tmp_path = PathBuf::from(tmp_os);
        {
            let mut file = std::fs::File::create(&tmp_path).unwrap();
            file.write_all(content.as_bytes()).unwrap();
            file.sync_all().unwrap();
        }
        let mut perms = std::fs::metadata(&tmp_path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&tmp_path, perms).unwrap();
        std::fs::rename(&tmp_path, path).unwrap();
    }

    #[test]
    fn is_executable_file_busy_detects_unix_errno_26() {
        let etxtbsy = std::io::Error::from_raw_os_error(26);
        assert_eq!(is_executable_file_busy(&etxtbsy), cfg!(unix));
        assert!(!is_executable_file_busy(&std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "missing",
        )));
        assert!(!is_executable_file_busy(&std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "denied",
        )));
    }

    #[tokio::test]
    async fn retry_spawn_on_etxtbsy_retries_transient_busy_exhausts_at_six_and_fast_fails_other_errors(
    ) {
        // Non-ETXTBSY errors fail immediately on attempt 1.
        let mut not_found_attempts = 0usize;
        let err = retry_spawn_on_etxtbsy(|| -> std::io::Result<()> {
            not_found_attempts += 1;
            Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "missing binary",
            ))
        })
        .await
        .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
        assert_eq!(not_found_attempts, 1);

        #[cfg(unix)]
        {
            // Transient ETXTBSY (errno 26) recovers cleanly on attempt 3.
            let mut recover_attempts = 0usize;
            let result = retry_spawn_on_etxtbsy(|| {
                recover_attempts += 1;
                if recover_attempts < 3 {
                    Err(std::io::Error::from_raw_os_error(26))
                } else {
                    Ok("spawned")
                }
            })
            .await
            .expect("transient ETXTBSY should succeed on retry");
            assert_eq!(result, "spawned");
            assert_eq!(recover_attempts, 3);

            // Persistent ETXTBSY exhausts all 6 attempts (1 initial + 5 backoff retries).
            let mut exhausted_attempts = 0usize;
            let exhausted = retry_spawn_on_etxtbsy(|| -> std::io::Result<()> {
                exhausted_attempts += 1;
                Err(std::io::Error::from_raw_os_error(26))
            })
            .await
            .unwrap_err();
            assert!(is_executable_file_busy(&exhausted));
            assert_eq!(exhausted_attempts, 6);
        }

        #[cfg(not(unix))]
        {
            let mut non_unix_attempts = 0usize;
            let _ = retry_spawn_on_etxtbsy(|| -> std::io::Result<()> {
                non_unix_attempts += 1;
                Err(std::io::Error::from_raw_os_error(26))
            })
            .await
            .unwrap_err();
            assert_eq!(non_unix_attempts, 1);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn spawn_command_retry_etxtbsy_reuses_command_across_failed_spawn() {
        let dir = tempfile::tempdir().unwrap();
        let fake_bin = dir.path().join("fake-reusable-bin");

        let mut cmd = Command::new(&fake_bin);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        // First spawn fails cleanly because the binary does not exist yet.
        let first_err = spawn_command_retry_etxtbsy(&mut cmd).await.unwrap_err();
        assert_eq!(first_err.kind(), std::io::ErrorKind::NotFound);

        // Creating the executable afterwards and reusing the exact same `Command` succeeds.
        write_fake_executable(&fake_bin, "#!/bin/sh\nprintf 'reused-ok'\n");
        let child = spawn_command_retry_etxtbsy(&mut cmd)
            .await
            .expect("reusing tokio::process::Command after failed spawn should succeed");
        let output = child.wait_with_output().await.unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"reused-ok");
    }

    #[test]
    fn missing_rclone_binary_returns_invalid_config_gracefully() {
        let err = RcloneObjectStore::new(RcloneConfig {
            remote_name: "huma-gdrive".to_string(),
            remote_path: "vault".to_string(),
            rclone_bin: Some("/nonexistent/path/to/rclone-missing-bin".to_string()),
        })
        .unwrap_err();
        assert!(matches!(err, StorageError::InvalidConfig(_)));
    }

    #[test]
    fn parses_rclone_about_30tb_and_unlimited_json() {
        let raw_30tb = r#"{"total":32985348833280,"used":2199023255552,"free":30786325577728,"trashed":4096}"#;
        let q = parse_rclone_about_json(raw_30tb).unwrap();
        assert!(!q.unlimited);
        assert_eq!(q.total_bytes, Some(32_985_348_833_280));
        assert_eq!(q.used_bytes, Some(2_199_023_255_552));
        assert_eq!(q.free_bytes, Some(30_786_325_577_728));
        assert_eq!(q.trashed_bytes, Some(4096));
        assert_eq!(q.source, "rclone-about");

        let raw_unlim = r#"{"used":50000000000,"trashed":0}"#;
        let q2 = parse_rclone_about_json(raw_unlim).unwrap();
        assert!(q2.unlimited);
        assert_eq!(q2.total_bytes, None);
        assert_eq!(q2.used_bytes, Some(50_000_000_000));
    }

    #[test]
    fn rejects_dash_prefixed_remote_names_against_flag_injection() {
        for bad in ["--config=/tmp/evil", "-v", "-bad:", "  --fast-list "] {
            let err = RcloneObjectStore::new(RcloneConfig {
                remote_name: bad.to_string(),
                remote_path: "vault".to_string(),
                rclone_bin: Some("/bin/sh".to_string()),
            })
            .unwrap_err();
            assert!(
                matches!(err, StorageError::InvalidConfig(_)),
                "expected InvalidConfig for remote_name '{bad}', got {err:?}"
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn passes_double_dash_before_positional_remote_arguments() {
        let dir = tempfile::tempdir().unwrap();
        let fake_bin = dir.path().join("fake-rclone");
        let log_file = dir.path().join("args.log");

        // Stub script records exact argv and returns valid responses for each subcommand
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\ncase \"$1\" in\n  cat) printf 'hello'; exit 0 ;;\n  rcat) cat >/dev/null; exit 0 ;;\n  lsjson)\n    if [ \"$2\" = \"--stat\" ]; then printf '{{}}'; exit 0; fi\n    printf '[]'; exit 0\n    ;;\n  deletefile) exit 0 ;;\n  about) printf '{{\"total\":1000,\"used\":100}}'; exit 0 ;;\n  *) exit 1 ;;\nesac\n",
            log_file.display()
        );
        write_fake_executable(&fake_bin, &script);

        let store = RcloneObjectStore::new(RcloneConfig {
            remote_name: "myremote".to_string(),
            remote_path: "vault".to_string(),
            rclone_bin: Some(fake_bin.to_string_lossy().into_owned()),
        })
        .unwrap();

        store
            .put("v2/test.txt", b"hello".to_vec(), PutOptions::default())
            .await
            .unwrap();
        assert_eq!(store.get("v2/test.txt").await.unwrap().unwrap().bytes, b"hello");
        assert!(store.exists("v2/test.txt").await.unwrap());
        assert!(store.list_prefix("v2/").await.unwrap().is_empty());
        store.delete("v2/test.txt").await.unwrap();
        let quota = store.storage_quota().await.unwrap().unwrap();
        assert_eq!(quota.total_bytes, Some(1000));

        let logged = std::fs::read_to_string(&log_file).unwrap();
        let lines: Vec<&str> = logged.lines().collect();
        assert_eq!(
            lines,
            vec![
                "rcat --log-level ERROR -- myremote:vault/v2/test.txt",
                "cat --log-level ERROR -- myremote:vault/v2/test.txt",
                "lsjson --stat --log-level ERROR -- myremote:vault/v2/test.txt",
                "lsjson --recursive --files-only --fast-list --log-level ERROR -- myremote:vault/v2",
                "deletefile --log-level ERROR -- myremote:vault/v2/test.txt",
                "about --json --log-level ERROR -- myremote:",
            ]
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn retries_transient_gdrive_403_rate_limit_on_put_many_and_put_until_success() {
        let dir = tempfile::tempdir().unwrap();
        let fake_bin = dir.path().join("fake-rclone-retry");
        let counter_file = dir.path().join("attempts.count");
        let stage_dirs_log = dir.path().join("stage_dirs.log");
        let rcat_body_file = dir.path().join("rcat_body.txt");

        // Fails attempts 1 and 2 with Google Drive shared client_id 403 Queries quota error,
        // then succeeds on attempt 3 while verifying staged files & stdin payload stay intact.
        let script = format!(
            r#"#!/bin/sh
set -eu
count=0
if [ -f '{counter}' ]; then
  count="$(cat '{counter}')"
fi
count=$((count + 1))
printf '%s' "$count" > '{counter}'

subcmd="$1"
if [ "$subcmd" = "copy" ]; then
  while [ "$#" -gt 0 ] && [ "$1" != "--" ]; do
    shift
  done
  shift # consume '--'
  src_dir="$1"
  printf '%s\n' "$src_dir" >> '{stage_log}'
  # Staging dir must still exist with both staged files on every retry attempt!
  if [ ! -f "$src_dir/v2/packfiles/a.hpak" ] || [ ! -f "$src_dir/v2/packfiles/b.hpak" ]; then
    echo "ERROR : staging files missing on attempt $count" >&2
    exit 1
  fi
fi

if [ "$count" -le 2 ]; then
  cat >&2 <<'EOF'
2026/12/04 06:00:00 CRITICAL: Failed to create file system for "huma-gdrive:HumaSync": couldn't find root directory ID: googleapi: Error 403: Quota exceeded for quota metric 'Queries' and limit 'Previous quota: Requests per minute' of service 'drive.googleapis.com' for consumer 'project_number:202264815644'.
EOF
  exit 1
fi

case "$subcmd" in
  copy) exit 0 ;;
  rcat) cat > '{rcat_body}'; exit 0 ;;
  *) exit 0 ;;
esac
"#,
            counter = counter_file.display(),
            stage_log = stage_dirs_log.display(),
            rcat_body = rcat_body_file.display(),
        );
        write_fake_executable(&fake_bin, &script);

        let store = RcloneObjectStore::new(RcloneConfig {
            remote_name: "huma-gdrive".to_string(),
            remote_path: "HumaSync".to_string(),
            rclone_bin: Some(fake_bin.to_string_lossy().into_owned()),
        })
        .unwrap()
        .with_rate_limit_backoff(4, vec![Duration::ZERO, Duration::ZERO, Duration::ZERO]);

        // 1. `put_many` retries attempts 1 & 2 and succeeds on attempt 3 using the SAME staging dir!
        let receipts = store
            .put_many(
                vec![
                    ("v2/packfiles/a.hpak".to_string(), b"pack-alpha".to_vec(), PutOptions::default()),
                    ("v2/packfiles/b.hpak".to_string(), b"pack-beta".to_vec(), PutOptions::default()),
                ],
                4,
            )
            .await
            .expect("put_many should succeed on attempt 3 after 2 rate-limit retries");
        assert_eq!(receipts.len(), 2);
        assert_eq!(std::fs::read_to_string(&counter_file).unwrap(), "3");
        let stage_dirs: Vec<String> = std::fs::read_to_string(&stage_dirs_log)
            .unwrap()
            .lines()
            .map(ToString::to_string)
            .collect();
        assert_eq!(stage_dirs.len(), 3);
        assert_eq!(
            stage_dirs[0], stage_dirs[1],
            "temp_dir must be reused across rate-limit retries without re-staging"
        );
        assert_eq!(
            stage_dirs[1], stage_dirs[2],
            "temp_dir must remain alive through attempt 3"
        );
        assert!(
            !Path::new(&stage_dirs[0]).exists(),
            "temp_dir must be cleaned up once put_many finishes"
        );

        // 2. `put` retries attempts 1 & 2 and succeeds on attempt 3 with intact stdin payload!
        let _ = std::fs::remove_file(&counter_file);
        let put_receipt = store
            .put("v2/writers/mac/0001.hwal", b"wal-payload-xyz".to_vec(), PutOptions::default())
            .await
            .expect("put should succeed on attempt 3 after 2 rate-limit retries");
        assert_eq!(put_receipt.bytes_written, b"wal-payload-xyz".len() as u64);
        assert_eq!(std::fs::read_to_string(&counter_file).unwrap(), "3");
        assert_eq!(
            std::fs::read_to_string(&rcat_body_file).unwrap(),
            "wal-payload-xyz"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn permanent_auth_errors_fail_immediately_without_retrying() {
        let dir = tempfile::tempdir().unwrap();
        let fake_bin = dir.path().join("fake-rclone-auth-fail");
        let counter_file = dir.path().join("auth_attempts.count");

        let script = format!(
            r#"#!/bin/sh
set -eu
count=0
if [ -f '{counter}' ]; then
  count="$(cat '{counter}')"
fi
count=$((count + 1))
printf '%s' "$count" > '{counter}'
cat >&2 <<'EOF'
2026/12/04 06:00:00 ERROR : Failed to copy: googleapi: Error 401: oauth2: cannot fetch token: invalid_grant
EOF
exit 1
"#,
            counter = counter_file.display()
        );
        write_fake_executable(&fake_bin, &script);

        let store = RcloneObjectStore::new(RcloneConfig {
            remote_name: "huma-gdrive".to_string(),
            remote_path: "HumaSync".to_string(),
            rclone_bin: Some(fake_bin.to_string_lossy().into_owned()),
        })
        .unwrap()
        .with_rate_limit_backoff(4, vec![Duration::ZERO, Duration::ZERO, Duration::ZERO]);

        // `put` fails on attempt 1 with Auth error (0 retries)
        let err_put = store
            .put("v2/test.txt", b"data".to_vec(), PutOptions::default())
            .await
            .unwrap_err();
        assert!(
            matches!(err_put, StorageError::Auth(_)),
            "expected StorageError::Auth, got {err_put:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&counter_file).unwrap(),
            "1",
            "permanent Auth error on put MUST fail immediately on attempt 1 without retrying"
        );

        // `put_many` fails on attempt 1 with Auth error (0 retries)
        let _ = std::fs::remove_file(&counter_file);
        let err_many = store
            .put_many(
                vec![
                    ("v2/a.bin".to_string(), b"a".to_vec(), PutOptions::default()),
                    ("v2/b.bin".to_string(), b"b".to_vec(), PutOptions::default()),
                ],
                4,
            )
            .await
            .unwrap_err();
        assert!(
            matches!(err_many, StorageError::Auth(_)),
            "expected StorageError::Auth, got {err_many:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&counter_file).unwrap(),
            "1",
            "permanent Auth error on put_many MUST fail immediately on attempt 1 without retrying"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn put_many_routes_large_single_packfile_to_rclone_copy_and_tiny_to_rcat() {
        let dir = tempfile::tempdir().unwrap();
        let fake_bin = dir.path().join("fake-rclone-single-wave");
        let invocations_log = dir.path().join("invocations.log");
        let staged_sizes_log = dir.path().join("staged_sizes.log");

        let script = format!(
            r#"#!/bin/sh
set -eu
printf '%s\n' "$*" >> '{invocations}'
subcmd="$1"
case "$subcmd" in
  copy)
    while [ "$#" -gt 0 ] && [ "$1" != "--" ]; do
      shift
    done
    shift # consume '--'
    src_dir="$1"
    (
      cd "$src_dir"
      find . -type f | sort | while IFS= read -r rel; do
        clean="${{rel#./}}"
        sz="$(wc -c < "$rel" | tr -d '[:space:]')"
        printf '%s=%s\n' "$clean" "$sz" >> '{staged_sizes}'
      done
    )
    exit 0
    ;;
  rcat)
    cat >/dev/null
    exit 0
    ;;
  *)
    exit 1
    ;;
esac
"#,
            invocations = invocations_log.display(),
            staged_sizes = staged_sizes_log.display(),
        );
        write_fake_executable(&fake_bin, &script);

        let store = RcloneObjectStore::new(RcloneConfig {
            remote_name: "huma-gdrive".to_string(),
            remote_path: "HumaSync".to_string(),
            rclone_bin: Some(fake_bin.to_string_lossy().into_owned()),
        })
        .unwrap();

        // 1. Single large packfile (>= 256 KiB) MUST use staged `rclone copy` (NOT `rcat`)
        let large_key = "v2/packfiles/yskj0849-9927/text-0001.hpak";
        let large_payload = vec![0x5Au8; RCLONE_RCAT_MAX_BYTES];
        let large_receipts = store
            .put_many(
                vec![(
                    large_key.to_string(),
                    large_payload,
                    PutOptions::default(),
                )],
                4,
            )
            .await
            .expect("single large packfile wave should succeed via rclone copy");
        assert_eq!(large_receipts.len(), 1);
        assert_eq!(large_receipts[0].key, large_key);
        assert_eq!(large_receipts[0].bytes_written, RCLONE_RCAT_MAX_BYTES as u64);

        // 2. Single tiny object (< 256 KiB) still short-circuits to `rclone rcat`
        let tiny_key = "v2/writers/yskj0849-9927/0001.hwal";
        let tiny_payload = b"tiny-wal-entry".to_vec();
        let tiny_receipts = store
            .put_many(
                vec![(
                    tiny_key.to_string(),
                    tiny_payload.clone(),
                    PutOptions::default(),
                )],
                4,
            )
            .await
            .expect("single tiny item should succeed via rclone rcat");
        assert_eq!(tiny_receipts.len(), 1);
        assert_eq!(tiny_receipts[0].bytes_written, tiny_payload.len() as u64);

        let lines: Vec<String> = std::fs::read_to_string(&invocations_log)
            .unwrap()
            .lines()
            .map(ToString::to_string)
            .collect();
        assert_eq!(lines.len(), 2, "expected 2 invocations, got: {lines:?}");
        assert!(
            lines[0].starts_with(
                "copy --transfers 8 --checkers 8 --no-traverse --no-check-dest --fast-list --retries 5 --retries-sleep 3s --low-level-retries 10 --drive-pacer-min-sleep 100ms --drive-chunk-size 8M --log-level ERROR -- "
            ),
            "single large item (>= 256 KiB) MUST use staged rclone copy with chunk/retry flags, got: {}",
            lines[0]
        );
        assert!(
            lines[0].ends_with(" huma-gdrive:HumaSync"),
            "unexpected rclone copy destination: {}",
            lines[0]
        );
        assert_eq!(
            lines[1],
            format!("rcat --log-level ERROR -- huma-gdrive:HumaSync/{tiny_key}"),
            "single tiny item (< 256 KiB) should still use rclone rcat"
        );

        let staged = std::fs::read_to_string(&staged_sizes_log).unwrap();
        assert_eq!(
            staged.trim(),
            format!("{large_key}={RCLONE_RCAT_MAX_BYTES}"),
            "large packfile must be staged with exact relative path and byte length"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn direct_large_put_uses_drive_chunk_size_and_batch_copy_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let fake_bin = dir.path().join("fake-rclone-slow-rcat");
        let invocations_log = dir.path().join("rcat_args.log");

        // Drain stdin, record argv, then sleep 1s so `single_op_timeout` (150ms) would fail
        // while `batch_copy_timeout` (5s) succeeds.
        let script = format!(
            r#"#!/bin/sh
set -eu
printf '%s\n' "$*" >> '{invocations}'
cat >/dev/null
sleep 1
exit 0
"#,
            invocations = invocations_log.display(),
        );
        write_fake_executable(&fake_bin, &script);

        let store = RcloneObjectStore::new(RcloneConfig {
            remote_name: "huma-gdrive".to_string(),
            remote_path: "HumaSync".to_string(),
            rclone_bin: Some(fake_bin.to_string_lossy().into_owned()),
        })
        .unwrap()
        .with_timeouts(Duration::from_millis(150), Duration::from_secs(5));

        // Direct large put (>= 256 KiB) uses batch_copy_timeout (5s) + --drive-chunk-size 8M
        let large_key = "v2/packfiles/dev/text-direct.hpak";
        let receipt = store
            .put(
                large_key,
                vec![0xABu8; RCLONE_RCAT_MAX_BYTES],
                PutOptions::default(),
            )
            .await
            .expect("direct large put must use batch_copy_timeout and succeed");
        assert_eq!(receipt.bytes_written, RCLONE_RCAT_MAX_BYTES as u64);

        // Direct small put (< 256 KiB) still enforces single_op_timeout (150ms) and omits --drive-chunk-size
        let err = store
            .put("v2/tiny.txt", b"tiny".to_vec(), PutOptions::default())
            .await
            .unwrap_err();
        assert!(
            matches!(err, StorageError::Transport(ref msg) if msg.contains("timed out")),
            "small put should time out under single_op_timeout, got: {err:?}"
        );

        let lines: Vec<String> = std::fs::read_to_string(&invocations_log)
            .unwrap()
            .lines()
            .map(ToString::to_string)
            .collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(
            lines[0],
            format!(
                "rcat --drive-chunk-size 8M --log-level ERROR -- huma-gdrive:HumaSync/{large_key}"
            )
        );
        assert_eq!(
            lines[1],
            "rcat --log-level ERROR -- huma-gdrive:HumaSync/v2/tiny.txt"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn list_prefix_targets_narrow_subdir_with_fast_list_reconstructs_keys_and_handles_missing_dir() {
        let dir = tempfile::tempdir().unwrap();
        let fake_bin = dir.path().join("fake-rclone-list");
        let log_file = dir.path().join("list_args.log");

        let script = format!(
            r#"#!/bin/sh
set -eu
printf '%s\n' "$*" >> '{log}'
target=""
for arg in "$@"; do
  target="$arg"
done
case "$target" in
  "huma-gdrive:HumaSync/v2/writers")
    printf '%s' '[{{"Path":"dev-mac/0001.hwal","Size":128,"ModTime":"2026-12-04T08:00:00Z","IsDir":false}},{{"Path":"dev-win/cursor.json","Size":64,"ModTime":"2026-12-04T08:01:00Z","IsDir":false}},{{"Path":"other-host/0001.hwal","Size":96,"ModTime":"2026-12-04T08:02:00Z","IsDir":false}},{{"Path":"dev-mac","Size":-1,"IsDir":true}}]'
    exit 0
    ;;
  "huma-gdrive:HumaSync/v2/epochs")
    echo "2026/12/04 08:00:00 ERROR : : error listing: directory not found" >&2
    exit 3
    ;;
  "huma-gdrive:HumaSync")
    printf '%s' '[{{"Path":"v2/manifest.json","Size":42,"IsDir":false}},{{"Path":"v2/writers/dev-mac/0001.hwal","Size":128,"IsDir":false}}]'
    exit 0
    ;;
  *)
    echo "ERROR : unexpected lsjson target: $target" >&2
    exit 1
    ;;
esac
"#,
            log = log_file.display()
        );
        write_fake_executable(&fake_bin, &script);

        let store = RcloneObjectStore::new(RcloneConfig {
            remote_name: "huma-gdrive".to_string(),
            remote_path: "HumaSync".to_string(),
            rclone_bin: Some(fake_bin.to_string_lossy().into_owned()),
        })
        .unwrap();

        // 1. Trailing-slash subdir prefix targets `v2/writers` with `--fast-list` & reconstructs full keys
        let writers = store.list_prefix("v2/writers/").await.unwrap();
        let writer_keys: Vec<&str> = writers.iter().map(|m| m.key.as_str()).collect();
        assert_eq!(
            writer_keys,
            vec![
                "v2/writers/dev-mac/0001.hwal",
                "v2/writers/dev-win/cursor.json",
                "v2/writers/other-host/0001.hwal",
            ]
        );
        assert_eq!(writers[0].size_bytes, 128);

        // 2. Partial-name prefix targets parent dir `v2/writers` and filters strictly to `dev-*`
        let dev_only = store.list_prefix("v2/writers/dev-").await.unwrap();
        let dev_keys: Vec<&str> = dev_only.iter().map(|m| m.key.as_str()).collect();
        assert_eq!(
            dev_keys,
            vec![
                "v2/writers/dev-mac/0001.hwal",
                "v2/writers/dev-win/cursor.json",
            ]
        );

        // 3. Missing directory (rclone exit code 3) maps cleanly to Ok(vec![])
        let epochs = store.list_prefix("v2/epochs/").await.unwrap();
        assert!(epochs.is_empty());

        // 4. Empty prefix targets remote root `huma-gdrive:HumaSync`
        let root_items = store.list_prefix("").await.unwrap();
        let root_keys: Vec<&str> = root_items.iter().map(|m| m.key.as_str()).collect();
        assert_eq!(
            root_keys,
            vec!["v2/manifest.json", "v2/writers/dev-mac/0001.hwal"]
        );

        let lines: Vec<String> = std::fs::read_to_string(&log_file)
            .unwrap()
            .lines()
            .map(ToString::to_string)
            .collect();
        assert_eq!(
            lines,
            vec![
                "lsjson --recursive --files-only --fast-list --log-level ERROR -- huma-gdrive:HumaSync/v2/writers",
                "lsjson --recursive --files-only --fast-list --log-level ERROR -- huma-gdrive:HumaSync/v2/writers",
                "lsjson --recursive --files-only --fast-list --log-level ERROR -- huma-gdrive:HumaSync/v2/epochs",
                "lsjson --recursive --files-only --fast-list --log-level ERROR -- huma-gdrive:HumaSync",
            ]
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn get_many_invokes_single_rclone_copy_with_files_from_raw_dedups_and_maps_missing_to_none(
    ) {
        let dir = tempfile::tempdir().unwrap();
        let remote_dir = dir.path().join("remote-root");
        let fake_bin = dir.path().join("fake-rclone-get-many");
        let invocations_log = dir.path().join("invocations.log");
        let manifests_log = dir.path().join("manifests.log");
        let work_paths_log = dir.path().join("work_paths.log");

        // Seed remote files (including binary bytes with NULs & non-UTF-8).
        let remote_files: Vec<(&str, Vec<u8>)> = vec![
            ("v2/writers/dev-a/wal/0001.hwal", b"wal-alpha-payload".to_vec()),
            ("v2/writers/dev-a/wal/0002.hwal", vec![0x00, 0xFF, 0x28, 0xB5, 0x2F, 0xFD, 0x42]),
            ("v2/writers/dev-b/wal/0001.hwal", b"wal-beta-payload".to_vec()),
            ("v2/packfiles/dev-a/text-0001.hpak", b"pack-payload-1".to_vec()),
            ("v2/packfiles/dev-a/text-0002.hpak", b"pack-payload-2".to_vec()),
            ("v2/packfiles/dev-a/text-0003.hpak", b"pack-payload-3".to_vec()),
            ("v2/packfiles/dev-a/text-0004.hpak", b"pack-payload-4".to_vec()),
        ];
        for (rel, bytes) in &remote_files {
            let p = remote_dir.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, bytes).unwrap();
        }

        let script = format!(
            r#"#!/bin/sh
set -eu
printf '%s\n' "$*" >> '{invocations}'
subcmd="$1"
shift
case "$subcmd" in
  cat)
    while [ "$#" -gt 0 ] && [ "$1" != "--" ]; do
      shift
    done
    shift # consume '--'
    target="$1"
    rel="${{target#huma-gdrive:HumaSync/}}"
    src="{remote}/$rel"
    if [ ! -f "$src" ]; then
      echo "ERROR : object not found" >&2
      exit 3
    fi
    cat "$src"
    exit 0
    ;;
  copy)
    list_file=""
    while [ "$#" -gt 0 ] && [ "$1" != "--" ]; do
      if [ "$1" = "--files-from-raw" ]; then
        shift
        list_file="$1"
      fi
      shift
    done
    shift # consume '--'
    src_remote="$1"
    dst_dir="$2"
    printf 'list=%s dst=%s src=%s\n' "$list_file" "$dst_dir" "$src_remote" >> '{work_paths}'
    cat "$list_file" >> '{manifests}'
    printf '%s\n' '---' >> '{manifests}'
    while IFS= read -r rel; do
      [ -z "$rel" ] && continue
      src="{remote}/$rel"
      if [ -f "$src" ]; then
        dst="$dst_dir/$rel"
        mkdir -p "$(dirname "$dst")"
        cp "$src" "$dst"
      fi
    done < "$list_file"
    exit 0
    ;;
  *)
    exit 1
    ;;
esac
"#,
            invocations = invocations_log.display(),
            remote = remote_dir.display(),
            work_paths = work_paths_log.display(),
            manifests = manifests_log.display(),
        );
        write_fake_executable(&fake_bin, &script);

        let store = RcloneObjectStore::new(RcloneConfig {
            remote_name: "huma-gdrive".to_string(),
            remote_path: "HumaSync".to_string(),
            rclone_bin: Some(fake_bin.to_string_lossy().into_owned()),
        })
        .unwrap();

        // 1. Empty slice -> 0 invocations
        let empty = store.get_many(&[], 8).await.unwrap();
        assert!(empty.is_empty());
        assert!(!invocations_log.exists());

        // 2. Single unique key (even with duplicate entries) -> delegates directly to `rclone cat`
        let single = store
            .get_many(
                &[
                    "v2/writers/dev-a/wal/0001.hwal".to_string(),
                    "v2/writers/dev-a/wal/0001.hwal".to_string(),
                ],
                8,
            )
            .await
            .unwrap();
        assert_eq!(single.len(), 1);
        assert_eq!(
            single["v2/writers/dev-a/wal/0001.hwal"]
                .as_ref()
                .unwrap()
                .bytes,
            b"wal-alpha-payload"
        );
        let lines_after_single: Vec<String> = std::fs::read_to_string(&invocations_log)
            .unwrap()
            .lines()
            .map(ToString::to_string)
            .collect();
        assert_eq!(
            lines_after_single,
            vec!["cat --log-level ERROR -- huma-gdrive:HumaSync/v2/writers/dev-a/wal/0001.hwal"]
        );

        // 3. Multi-key batch (duplicates + binary payload + missing key) -> 1 single `rclone copy --files-from-raw`
        let _ = std::fs::remove_file(&invocations_log);
        let req_keys = vec![
            "v2/writers/dev-a/wal/0001.hwal".to_string(),
            "v2/writers/dev-a/wal/0002.hwal".to_string(),
            "v2/writers/dev-a/wal/0001.hwal".to_string(), // duplicate
            "v2/writers/dev-b/wal/0001.hwal".to_string(),
            "v2/writers/dev-b/wal/missing-9999.hwal".to_string(),
        ];
        let res = store.get_many(&req_keys, 8).await.unwrap();
        assert_eq!(res.len(), 4);
        assert_eq!(
            res["v2/writers/dev-a/wal/0001.hwal"]
                .as_ref()
                .unwrap()
                .bytes,
            b"wal-alpha-payload"
        );
        assert_eq!(
            res["v2/writers/dev-a/wal/0002.hwal"]
                .as_ref()
                .unwrap()
                .bytes,
            vec![0x00, 0xFF, 0x28, 0xB5, 0x2F, 0xFD, 0x42]
        );
        assert_eq!(
            res["v2/writers/dev-b/wal/0001.hwal"]
                .as_ref()
                .unwrap()
                .bytes,
            b"wal-beta-payload"
        );
        assert!(res["v2/writers/dev-b/wal/missing-9999.hwal"].is_none());

        let batch_invocations: Vec<String> = std::fs::read_to_string(&invocations_log)
            .unwrap()
            .lines()
            .map(ToString::to_string)
            .collect();
        assert_eq!(
            batch_invocations.len(),
            1,
            "multi-key get_many MUST invoke rclone copy once, got: {batch_invocations:?}"
        );
        assert!(
            batch_invocations[0].starts_with("copy --files-from-raw ")
                && batch_invocations[0].contains(
                    " --transfers 8 --checkers 8 --no-traverse --fast-list --retries 5 --retries-sleep 3s --low-level-retries 10 --drive-pacer-min-sleep 100ms --drive-pacer-burst 200 --log-level ERROR -- huma-gdrive:HumaSync "
                ),
            "unexpected rclone copy-get flags: {}",
            batch_invocations[0]
        );

        // Verify manifest was outside staging dir, contained deduplicated relative paths, and was cleaned up.
        let wp_line = std::fs::read_to_string(&work_paths_log).unwrap();
        let wp_parts: Vec<&str> = wp_line.split_whitespace().collect();
        let list_path = Path::new(wp_parts[0].strip_prefix("list=").unwrap());
        let dst_path = Path::new(wp_parts[1].strip_prefix("dst=").unwrap());
        assert!(
            !list_path.starts_with(dst_path),
            "files-from-raw manifest ({}) MUST be outside staging dir ({})",
            list_path.display(),
            dst_path.display()
        );
        assert!(
            !list_path.exists() && !dst_path.exists(),
            "temp manifest and staging dir must be cleaned up after get_many"
        );

        let manifest_text = std::fs::read_to_string(&manifests_log).unwrap();
        let manifest_lines: Vec<&str> = manifest_text.lines().take_while(|l| *l != "---").collect();
        assert_eq!(
            manifest_lines,
            vec![
                "v2/writers/dev-a/wal/0001.hwal",
                "v2/writers/dev-a/wal/0002.hwal",
                "v2/writers/dev-b/wal/0001.hwal",
                "v2/writers/dev-b/wal/missing-9999.hwal",
            ]
        );

        // 4. Bounded batching: 7 unique keys with batch_size = 3 -> 2 `copy` calls (3 + 3) + 1 `cat` (1)
        let _ = std::fs::remove_file(&invocations_log);
        let chunked_store = store.with_get_many_batch_size(3);
        let seven_keys: Vec<String> = remote_files.iter().map(|(k, _)| (*k).to_string()).collect();
        let chunked_res = chunked_store.get_many(&seven_keys, 8).await.unwrap();
        assert_eq!(chunked_res.len(), 7);
        for (k, expected) in &remote_files {
            assert_eq!(chunked_res[*k].as_ref().unwrap().bytes, *expected);
        }
        let chunked_invocations: Vec<String> = std::fs::read_to_string(&invocations_log)
            .unwrap()
            .lines()
            .map(ToString::to_string)
            .collect();
        assert_eq!(chunked_invocations.len(), 3);
        assert!(chunked_invocations[0].starts_with("copy --files-from-raw "));
        assert!(chunked_invocations[1].starts_with("copy --files-from-raw "));
        assert!(chunked_invocations[2].starts_with("cat --log-level ERROR -- "));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn get_many_rejects_path_traversal_absolute_and_control_char_keys_before_spawning() {
        let dir = tempfile::tempdir().unwrap();
        let fake_bin = dir.path().join("fake-rclone-never-spawn");
        let invocations_log = dir.path().join("invocations.log");

        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexit 1\n",
            invocations_log.display()
        );
        write_fake_executable(&fake_bin, &script);

        let store = RcloneObjectStore::new(RcloneConfig {
            remote_name: "huma-gdrive".to_string(),
            remote_path: "HumaSync".to_string(),
            rclone_bin: Some(fake_bin.to_string_lossy().into_owned()),
        })
        .unwrap();

        for bad_key in [
            "../escape.txt",
            "v2/../../etc/passwd",
            "/etc/passwd",
            "v2/line1\nv2/injected",
            "v2/win\\backslash.txt",
            "v2/./dot.txt",
            "",
        ] {
            // Single-key bad path
            let err_single = store.get_many(&[bad_key.to_string()], 4).await.unwrap_err();
            assert!(
                matches!(err_single, StorageError::InvalidConfig(_)),
                "single-key expected InvalidConfig for '{bad_key}', got {err_single:?}"
            );

            // Multi-key batch containing a bad path
            let err_batch = store
                .get_many(&["v2/ok.hwal".to_string(), bad_key.to_string()], 4)
                .await
                .unwrap_err();
            assert!(
                matches!(err_batch, StorageError::InvalidConfig(_)),
                "batch expected InvalidConfig for '{bad_key}', got {err_batch:?}"
            );
        }

        assert!(
            !invocations_log.exists(),
            "rejected bad keys must NEVER spawn rclone"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn get_many_retries_rate_limit_reusing_manifest_and_fails_fast_on_auth() {
        let dir = tempfile::tempdir().unwrap();
        let fake_bin = dir.path().join("fake-rclone-get-retry");
        let counter_file = dir.path().join("attempts.count");
        let paths_log = dir.path().join("retry_paths.log");

        let script = format!(
            r#"#!/bin/sh
set -eu
count=0
if [ -f '{counter}' ]; then
  count="$(cat '{counter}')"
fi
count=$((count + 1))
printf '%s' "$count" > '{counter}'

list_file=""
while [ "$#" -gt 0 ] && [ "$1" != "--" ]; do
  if [ "$1" = "--files-from-raw" ]; then
    shift
    list_file="$1"
  fi
  shift
done
shift # consume '--'
shift # consume remote_root
dst_dir="$1"
printf '%s|%s\n' "$list_file" "$dst_dir" >> '{paths}'

if [ ! -f "$list_file" ]; then
  echo "ERROR : manifest file disappeared on attempt $count" >&2
  exit 1
fi

if [ "$count" -le 2 ]; then
  cat >&2 <<'EOF'
2026/12/05 04:00:00 ERROR : Attempt 1/5 failed with 1 errors and: googleapi: Error 403: User rate limit exceeded., userRateLimitExceeded
EOF
  exit 1
fi

while IFS= read -r rel; do
  [ -z "$rel" ] && continue
  dst="$dst_dir/$rel"
  mkdir -p "$(dirname "$dst")"
  printf 'body:%s' "$rel" > "$dst"
done < "$list_file"
exit 0
"#,
            counter = counter_file.display(),
            paths = paths_log.display(),
        );
        write_fake_executable(&fake_bin, &script);

        let store = RcloneObjectStore::new(RcloneConfig {
            remote_name: "huma-gdrive".to_string(),
            remote_path: "HumaSync".to_string(),
            rclone_bin: Some(fake_bin.to_string_lossy().into_owned()),
        })
        .unwrap()
        .with_rate_limit_backoff(4, vec![Duration::ZERO, Duration::ZERO, Duration::ZERO]);

        let out = store
            .get_many(
                &["v2/a.hwal".to_string(), "v2/b.hwal".to_string()],
                8,
            )
            .await
            .expect("get_many should succeed on attempt 3 after 2 rate-limit retries");
        assert_eq!(out["v2/a.hwal"].as_ref().unwrap().bytes, b"body:v2/a.hwal");
        assert_eq!(out["v2/b.hwal"].as_ref().unwrap().bytes, b"body:v2/b.hwal");
        assert_eq!(std::fs::read_to_string(&counter_file).unwrap(), "3");

        let logged: Vec<String> = std::fs::read_to_string(&paths_log)
            .unwrap()
            .lines()
            .map(ToString::to_string)
            .collect();
        assert_eq!(logged.len(), 3);
        assert_eq!(logged[0], logged[1]);
        assert_eq!(logged[1], logged[2]);
        let (list_p, dst_p) = logged[0].split_once('|').unwrap();
        assert!(
            !Path::new(list_p).exists() && !Path::new(dst_p).exists(),
            "temp manifest and staging dir must be deleted after retried get_many finishes"
        );

        // Permanent 401 Auth error fails immediately on attempt 1 with 0 retries and cleans up temp dir.
        let auth_bin = dir.path().join("fake-rclone-get-auth");
        let auth_counter = dir.path().join("auth.count");
        let auth_paths = dir.path().join("auth_paths.log");
        let auth_script = format!(
            r#"#!/bin/sh
set -eu
count=0
if [ -f '{counter}' ]; then
  count="$(cat '{counter}')"
fi
count=$((count + 1))
printf '%s' "$count" > '{counter}'
list_file=""
while [ "$#" -gt 0 ] && [ "$1" != "--" ]; do
  if [ "$1" = "--files-from-raw" ]; then
    shift
    list_file="$1"
  fi
  shift
done
shift
shift
dst_dir="$1"
printf '%s|%s\n' "$list_file" "$dst_dir" >> '{paths}'
echo "2026/12/05 04:00:00 ERROR : Failed to copy: googleapi: Error 401: invalid_grant" >&2
exit 1
"#,
            counter = auth_counter.display(),
            paths = auth_paths.display(),
        );
        write_fake_executable(&auth_bin, &auth_script);

        let auth_store = RcloneObjectStore::new(RcloneConfig {
            remote_name: "huma-gdrive".to_string(),
            remote_path: "HumaSync".to_string(),
            rclone_bin: Some(auth_bin.to_string_lossy().into_owned()),
        })
        .unwrap()
        .with_rate_limit_backoff(4, vec![Duration::ZERO, Duration::ZERO, Duration::ZERO]);

        let err = auth_store
            .get_many(&["v2/a.hwal".to_string(), "v2/b.hwal".to_string()], 4)
            .await
            .unwrap_err();
        assert!(matches!(err, StorageError::Auth(_)), "got {err:?}");
        assert_eq!(std::fs::read_to_string(&auth_counter).unwrap(), "1");
        let auth_logged = std::fs::read_to_string(&auth_paths).unwrap();
        let (a_list, a_dst) = auth_logged.trim().split_once('|').unwrap();
        assert!(!Path::new(a_list).exists() && !Path::new(a_dst).exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn get_many_kills_hung_subprocess_and_cleans_up_temp_dir_on_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let hang_bin = dir.path().join("fake-rclone-get-hang");
        let paths_log = dir.path().join("hang_paths.log");

        let script = format!(
            "#!/bin/sh\nset -eu\nprintf '%s\\n' \"$@\" > '{}'\nsleep 30\n",
            paths_log.display(),
        );
        write_fake_executable(&hang_bin, &script);

        let store = RcloneObjectStore::new(RcloneConfig {
            remote_name: "huma-gdrive".to_string(),
            remote_path: "HumaSync".to_string(),
            rclone_bin: Some(hang_bin.to_string_lossy().into_owned()),
        })
        .unwrap()
        .with_timeouts(Duration::from_millis(600), Duration::from_millis(600));

        let started = Instant::now();
        let err = store
            .get_many(&["v2/a.hwal".to_string(), "v2/b.hwal".to_string()], 8)
            .await
            .unwrap_err();
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "timeout must kill hung rclone copy-get promptly, elapsed={:?}",
            started.elapsed()
        );
        assert!(
            matches!(err, StorageError::Transport(ref msg) if msg.contains("copy-get timed out")),
            "expected copy-get timeout error without fallback, got: {err:?}"
        );

        let logged_args: Vec<String> = std::fs::read_to_string(&paths_log)
            .unwrap()
            .lines()
            .map(ToString::to_string)
            .collect();
        let list_idx = logged_args
            .iter()
            .position(|a| a == "--files-from-raw")
            .expect("expected --files-from-raw arg in logged argv");
        let list_p = &logged_args[list_idx + 1];
        let dst_p = logged_args.last().expect("expected destination staging dir");
        assert!(
            !Path::new(list_p).exists() && !Path::new(dst_p).exists(),
            "temp manifest and staging dir must be deleted after timeout"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn get_many_falls_back_to_capped_per_key_get_when_files_from_raw_unsupported() {
        let dir = tempfile::tempdir().unwrap();
        let fake_bin = dir.path().join("fake-rclone-old-no-files-from-raw");
        let invocations_log = dir.path().join("invocations.log");
        let copy_paths_log = dir.path().join("copy_paths.log");
        let active_dir = dir.path().join("active-cats");
        let max_conc_file = dir.path().join("max_concurrency.log");
        std::fs::create_dir_all(&active_dir).unwrap();

        let script = format!(
            r#"#!/bin/sh
set -eu
printf '%s\n' "$*" >> '{invocations}'
subcmd="$1"
shift
case "$subcmd" in
  copy)
    list_file=""
    while [ "$#" -gt 0 ] && [ "$1" != "--" ]; do
      if [ "$1" = "--files-from-raw" ]; then
        shift
        list_file="$1"
      fi
      shift
    done
    shift
    shift
    dst_dir="$1"
    printf '%s|%s\n' "$list_file" "$dst_dir" >> '{copy_paths}'
    echo "Error: unknown flag: --files-from-raw" >&2
    echo "2026/12/05 04:00:00 NOTICE: Fatal error: unknown flag: --files-from-raw" >&2
    exit 1
    ;;
  cat)
    while [ "$#" -gt 0 ] && [ "$1" != "--" ]; do
      shift
    done
    shift
    target="$1"
    rel="${{target#huma-gdrive:HumaSync/}}"
    marker="{active_dir}/pid-$$"
    : > "$marker"
    cnt="$(ls -1 '{active_dir}' | wc -l | tr -d '[:space:]')"
    printf '%s\n' "$cnt" >> '{max_conc}'
    sleep 0.05
    rm -f "$marker"
    if [ "$rel" = "v2/missing.hwal" ]; then
      echo "ERROR : object not found" >&2
      exit 3
    fi
    printf 'cat-body:%s' "$rel"
    exit 0
    ;;
  *)
    exit 1
    ;;
esac
"#,
            invocations = invocations_log.display(),
            copy_paths = copy_paths_log.display(),
            active_dir = active_dir.display(),
            max_conc = max_conc_file.display(),
        );
        write_fake_executable(&fake_bin, &script);

        // Even with batch_size=2 and concurrency=16, fallback must:
        // 1) attempt `copy --files-from-raw` ONLY ONCE across all 6 keys,
        // 2) clean up the copy temp dir,
        // 3) fetch all 6 keys via `cat` with concurrency capped <= 4,
        // 4) preserve `None` for missing keys.
        let store = RcloneObjectStore::new(RcloneConfig {
            remote_name: "huma-gdrive".to_string(),
            remote_path: "HumaSync".to_string(),
            rclone_bin: Some(fake_bin.to_string_lossy().into_owned()),
        })
        .unwrap()
        .with_get_many_batch_size(2);

        let keys = vec![
            "v2/k1.hwal".to_string(),
            "v2/k2.hwal".to_string(),
            "v2/k3.hwal".to_string(),
            "v2/k4.hwal".to_string(),
            "v2/k5.hwal".to_string(),
            "v2/missing.hwal".to_string(),
        ];

        let out = store.get_many(&keys, 16).await.unwrap();
        assert_eq!(out.len(), 6);
        for k in ["v2/k1.hwal", "v2/k2.hwal", "v2/k3.hwal", "v2/k4.hwal", "v2/k5.hwal"] {
            assert_eq!(
                out[k].as_ref().unwrap().bytes,
                format!("cat-body:{k}").into_bytes()
            );
        }
        assert!(out["v2/missing.hwal"].is_none());

        let inv_lines: Vec<String> = std::fs::read_to_string(&invocations_log)
            .unwrap()
            .lines()
            .map(ToString::to_string)
            .collect();
        let copy_count = inv_lines.iter().filter(|l| l.starts_with("copy ")).count();
        let cat_count = inv_lines.iter().filter(|l| l.starts_with("cat ")).count();
        assert_eq!(
            copy_count, 1,
            "unsupported --files-from-raw must fall back immediately without repeating copy on later batches"
        );
        assert_eq!(cat_count, 6);

        let peak_concurrency = std::fs::read_to_string(&max_conc_file)
            .unwrap()
            .lines()
            .filter_map(|l| l.trim().parse::<usize>().ok())
            .max()
            .unwrap_or(0);
        assert!(
            peak_concurrency <= RCLONE_GET_MANY_FALLBACK_MAX_CONCURRENCY,
            "fallback per-key get concurrency must be capped <= {}, observed peak={peak_concurrency}",
            RCLONE_GET_MANY_FALLBACK_MAX_CONCURRENCY
        );

        let copy_logged = std::fs::read_to_string(&copy_paths_log).unwrap();
        let (list_p, dst_p) = copy_logged.trim().split_once('|').unwrap();
        assert!(!Path::new(list_p).exists() && !Path::new(dst_p).exists());
    }

    #[test]
    fn validate_rclone_relative_key_and_unsupported_flag_detection() {
        assert_eq!(
            validate_rclone_relative_key("v2/writers/dev/0001.hwal").unwrap(),
            "v2/writers/dev/0001.hwal"
        );
        for bad in [
            "/etc/passwd",
            "../escape.txt",
            "v2/../escape.txt",
            "v2/./dot.txt",
            "v2/a\nb.txt",
            "v2/a\\b.txt",
            "",
        ] {
            assert!(
                matches!(
                    validate_rclone_relative_key(bad),
                    Err(StorageError::InvalidConfig(_))
                ),
                "expected InvalidConfig for '{bad}'"
            );
        }

        assert!(is_rclone_unsupported_flag_error(
            "Error: unknown flag: --files-from-raw\n"
        ));
        assert!(is_rclone_unsupported_flag_error(
            "2026/12/05 04:00:00 NOTICE: Fatal error: unknown flag: --files-from-raw"
        ));
        assert!(is_rclone_unsupported_flag_error(
            "flag provided but not defined: -files-from-raw"
        ));
        assert!(!is_rclone_unsupported_flag_error(
            "ERROR : googleapi: Error 403: User rate limit exceeded"
        ));
        assert!(!is_rclone_unsupported_flag_error(
            "ERROR : connection reset by peer"
        ));
    }
}
