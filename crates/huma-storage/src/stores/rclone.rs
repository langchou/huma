//! Optional `rclone://` [`ObjectStore`] channel via `tokio::process::Command`
//! (`cat`, `rcat`, `lsjson`, `deletefile`, `about --json`), gracefully returning
//! [`StorageError::InvalidConfig`] when the `rclone` binary is unavailable.

use crate::stores::{normalize_object_key, normalize_prefix, sanitize_error_snippet};
use crate::{
    ObjectMeta, ObjectPayload, ObjectStore, ProviderStorageQuota, PutOptions, PutReceipt,
    RemoteKind, StorageError, StorageResult, VerifyReport,
};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Instant;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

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

/// Optional `rclone://` [`ObjectStore`] backed by `tokio::process::Command`.
#[derive(Debug, Clone)]
pub struct RcloneObjectStore {
    bin: PathBuf,
    remote_name: String,
    remote_path: String,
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
        })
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
        Command::new(&self.bin)
            .args(args)
            .env("NO_COLOR", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .await
            .map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    StorageError::InvalidConfig(format!(
                        "rclone binary '{}' not found: {e}",
                        self.bin.display()
                    ))
                } else {
                    StorageError::Transport(format!("failed spawning rclone: {e}"))
                }
            })
    }
}

fn is_rclone_not_found(code: Option<i32>, stderr: &str) -> bool {
    if matches!(code, Some(3) | Some(4)) {
        return true;
    }
    let lower = stderr.to_ascii_lowercase();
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
                    sanitize_error_snippet(&stderr)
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
                    sanitize_error_snippet(&stderr)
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
        let out = self.run_args(&["cat", "--", &target]).await?;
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
        Err(StorageError::Transport(format!(
            "rclone cat '{target}' failed: {}",
            sanitize_error_snippet(&stderr)
        )))
    }

    async fn put(&self, key: &str, bytes: Vec<u8>, opts: PutOptions) -> StorageResult<PutReceipt> {
        let norm = normalize_object_key(key)?;
        if opts.if_none_match && self.exists(&norm).await? {
            return Err(StorageError::PreconditionFailed { key: norm });
        }

        let target = self.target(&norm);
        let bytes_written = bytes.len() as u64;
        let mut child = Command::new(&self.bin)
            .args(["rcat", "--", &target])
            .env("NO_COLOR", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| StorageError::Transport(format!("failed spawning rclone rcat: {e}")))?;

        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(&bytes).await?;
            stdin.shutdown().await?;
        }

        let out = child
            .wait_with_output()
            .await
            .map_err(|e| StorageError::Transport(format!("rclone rcat wait failed: {e}")))?;

        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Err(StorageError::Transport(format!(
                "rclone rcat '{target}' failed: {}",
                sanitize_error_snippet(&stderr)
            )));
        }

        Ok(PutReceipt {
            key: norm,
            etag: None,
            bytes_written,
            created: true,
        })
    }

    async fn exists(&self, key: &str) -> StorageResult<bool> {
        let norm = normalize_object_key(key)?;
        let target = self.target(&norm);
        let out = self.run_args(&["lsjson", "--stat", "--", &target]).await?;
        if out.status.success() {
            return Ok(true);
        }
        let stderr = String::from_utf8_lossy(&out.stderr);
        if is_rclone_not_found(out.status.code(), &stderr) {
            return Ok(false);
        }
        Err(StorageError::Transport(format!(
            "rclone lsjson --stat '{target}' failed: {}",
            sanitize_error_snippet(&stderr)
        )))
    }

    async fn list_prefix(&self, prefix: &str) -> StorageResult<Vec<ObjectMeta>> {
        let norm_prefix = normalize_prefix(prefix)?;
        let base_target = self.target("");
        let out = self
            .run_args(&["lsjson", "--recursive", "--files-only", "--", &base_target])
            .await?;

        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            if is_rclone_not_found(out.status.code(), &stderr) {
                return Ok(Vec::new());
            }
            return Err(StorageError::Transport(format!(
                "rclone lsjson '{base_target}' failed: {}",
                sanitize_error_snippet(&stderr)
            )));
        }

        let entries: Vec<RcloneLsJsonEntry> = serde_json::from_slice(&out.stdout)?;
        let mut results: Vec<ObjectMeta> = entries
            .into_iter()
            .filter(|e| !e.is_dir)
            .filter_map(|e| {
                let key = e.path.trim_matches('/').to_string();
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
        let out = self.run_args(&["deletefile", "--", &target]).await?;
        if out.status.success() {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&out.stderr);
        if is_rclone_not_found(out.status.code(), &stderr) {
            return Ok(());
        }
        Err(StorageError::Transport(format!(
            "rclone deletefile '{target}' failed: {}",
            sanitize_error_snippet(&stderr)
        )))
    }

    async fn storage_quota(&self) -> StorageResult<Option<ProviderStorageQuota>> {
        let root_remote = format!("{}:", self.remote_name);
        let out = self.run_args(&["about", "--json", "--", &root_remote]).await?;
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
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let fake_bin = dir.path().join("fake-rclone");
        let log_file = dir.path().join("args.log");

        // Stub script records exact argv and returns valid responses for each subcommand
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\ncase \"$1\" in\n  cat) printf 'hello'; exit 0 ;;\n  rcat) cat >/dev/null; exit 0 ;;\n  lsjson)\n    if [ \"$2\" = \"--stat\" ]; then printf '{{}}'; exit 0; fi\n    printf '[]'; exit 0\n    ;;\n  deletefile) exit 0 ;;\n  about) printf '{{\"total\":1000,\"used\":100}}'; exit 0 ;;\n  *) exit 1 ;;\nesac\n",
            log_file.display()
        );
        std::fs::write(&fake_bin, script).unwrap();
        let mut perms = std::fs::metadata(&fake_bin).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fake_bin, perms).unwrap();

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
                "rcat -- myremote:vault/v2/test.txt",
                "cat -- myremote:vault/v2/test.txt",
                "lsjson --stat -- myremote:vault/v2/test.txt",
                "lsjson --recursive --files-only -- myremote:vault",
                "deletefile -- myremote:vault/v2/test.txt",
                "about --json -- myremote:",
            ]
        );
    }
}
