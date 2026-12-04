//! Pure-Rust local filesystem [`ObjectStore`] (`local://`) with atomic tmp+rename writes,
//! `OpenOptions::create_new(true)` conditional `If-None-Match` creation, and prefix listing.

use crate::stores::{normalize_object_key, normalize_prefix};
use crate::{
    ObjectMeta, ObjectPayload, ObjectStore, PutOptions, PutReceipt, RemoteKind, StorageError,
    StorageResult, VerifyReport,
};
use chrono::{DateTime, Utc};
use huma_core::hash::sha256_hex;
use std::fs::{self, OpenOptions};
use std::io::{SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;
use tokio::io::{AsyncReadExt, AsyncSeekExt};

static LOCAL_TMP_COUNTER: AtomicU64 = AtomicU64::new(1);
const TMP_PREFIX: &str = ".huma-tmp-";

/// Local directory [`ObjectStore`] implementation (`local://` and filesystem paths).
#[derive(Debug, Clone)]
pub struct LocalObjectStore {
    root: PathBuf,
}

impl LocalObjectStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn object_path(&self, normalized_key: &str) -> PathBuf {
        let mut path = self.root.clone();
        for seg in normalized_key.split('/') {
            path.push(seg);
        }
        path
    }
}

fn format_system_time_rfc3339(time: std::io::Result<std::time::SystemTime>) -> Option<String> {
    time.ok().map(|st| DateTime::<Utc>::from(st).to_rfc3339())
}

fn compute_etag(bytes: &[u8]) -> String {
    format!("\"{}\"", &sha256_hex(bytes)[..32])
}

fn atomic_write_file(dest: &Path, bytes: &[u8]) -> StorageResult<bool> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let created = !dest.exists();
    let seq = LOCAL_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let file_name = dest
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("object");
    let tmp_path = dest.with_file_name(format!("{TMP_PREFIX}{pid}-{seq}-{file_name}"));

    let write_res = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        file.write_all(bytes)?;
        file.flush()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(StorageError::Io(err));
    }

    if let Err(err) = fs::rename(&tmp_path, dest) {
        let _ = fs::remove_file(&tmp_path);
        return Err(StorageError::Io(err));
    }

    Ok(created)
}

fn collect_files_under(
    root: &Path,
    dir: &Path,
    norm_prefix: &str,
    out: &mut Vec<ObjectMeta>,
) -> StorageResult<()> {
    let entries = match fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(StorageError::Io(err)),
    };

    for entry_res in entries {
        let entry = entry_res?;
        let file_name = entry.file_name();
        let name_str = file_name.to_string_lossy();
        if name_str.starts_with(TMP_PREFIX) {
            continue;
        }
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            collect_files_under(root, &path, norm_prefix, out)?;
        } else if file_type.is_file() {
            let Ok(rel) = path.strip_prefix(root) else {
                continue;
            };
            let key = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            if key.starts_with(norm_prefix) {
                let meta = entry.metadata()?;
                out.push(ObjectMeta {
                    key,
                    size_bytes: meta.len(),
                    etag: None,
                    last_modified: format_system_time_rfc3339(meta.modified()),
                });
            }
        }
    }
    Ok(())
}

#[async_trait::async_trait]
impl ObjectStore for LocalObjectStore {
    fn kind(&self) -> RemoteKind {
        RemoteKind::Local
    }

    fn supports_conditional_put(&self) -> bool {
        true
    }

    async fn verify(&self) -> StorageResult<VerifyReport> {
        let start = Instant::now();
        let root = self.root.clone();
        let res = tokio::task::spawn_blocking(move || -> StorageResult<()> {
            fs::create_dir_all(&root)?;
            if !root.is_dir() {
                return Err(StorageError::InvalidConfig(format!(
                    "local remote path '{}' is not a directory",
                    root.display()
                )));
            }
            // Probe writability with a temporary probe file
            let seq = LOCAL_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let probe = root.join(format!("{TMP_PREFIX}verify-{}-{seq}", std::process::id()));
            {
                let mut f = OpenOptions::new().write(true).create_new(true).open(&probe)?;
                f.write_all(b"ok")?;
            }
            let _ = fs::remove_file(&probe);
            Ok(())
        })
        .await
        .map_err(|e| StorageError::Other(format!("verify task panicked: {e}")))?;

        match res {
            Ok(()) => Ok(VerifyReport {
                ok: true,
                kind: RemoteKind::Local,
                latency_ms: start.elapsed().as_millis() as u64,
                supports_conditional_put: true,
                details: Some(format!("Local directory '{}' is writable.", self.root.display())),
            }),
            Err(err) => Ok(VerifyReport {
                ok: false,
                kind: RemoteKind::Local,
                latency_ms: start.elapsed().as_millis() as u64,
                supports_conditional_put: true,
                details: Some(err.to_string()),
            }),
        }
    }

    async fn get(&self, key: &str) -> StorageResult<Option<ObjectPayload>> {
        let norm = normalize_object_key(key)?;
        let path = self.object_path(&norm);
        tokio::task::spawn_blocking(move || -> StorageResult<Option<ObjectPayload>> {
            let bytes = match fs::read(&path) {
                Ok(b) => b,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(err) => return Err(StorageError::Io(err)),
            };
            let meta = fs::metadata(&path)?;
            let etag = compute_etag(&bytes);
            Ok(Some(ObjectPayload {
                bytes,
                etag: Some(etag),
                content_type: None,
                last_modified: format_system_time_rfc3339(meta.modified()),
            }))
        })
        .await
        .map_err(|e| StorageError::Other(format!("local get task panicked: {e}")))?
    }

    async fn get_range(
        &self,
        key: &str,
        offset: u64,
        length: u64,
    ) -> StorageResult<Option<Vec<u8>>> {
        let norm = normalize_object_key(key)?;
        let path = self.object_path(&norm);
        let mut file = match tokio::fs::File::open(&path).await {
            Ok(f) => f,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(StorageError::Io(err)),
        };
        let file_len = file.metadata().await?.len();
        if length == 0 {
            if offset > file_len {
                return Err(StorageError::Transport(format!(
                    "local get_range '{norm}' offset {offset} exceeds file size {file_len}"
                )));
            }
            return Ok(Some(Vec::new()));
        }
        if offset >= file_len {
            return Err(StorageError::Transport(format!(
                "local get_range '{norm}' [{offset}..+{length}) out of bounds for size {file_len}"
            )));
        }
        file.seek(SeekFrom::Start(offset)).await?;
        let to_read = length.min(file_len - offset);
        let mut buf = Vec::with_capacity(to_read.min(16 * 1024 * 1024) as usize);
        file.take(length).read_to_end(&mut buf).await?;
        Ok(Some(buf))
    }

    async fn put(&self, key: &str, bytes: Vec<u8>, opts: PutOptions) -> StorageResult<PutReceipt> {
        let norm = normalize_object_key(key)?;
        let path = self.object_path(&norm);
        tokio::task::spawn_blocking(move || -> StorageResult<PutReceipt> {
            let etag = compute_etag(&bytes);
            let len = bytes.len() as u64;

            if opts.if_none_match {
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent)?;
                }
                let mut file = match OpenOptions::new().write(true).create_new(true).open(&path) {
                    Ok(f) => f,
                    Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                        return Err(StorageError::PreconditionFailed { key: norm });
                    }
                    Err(err) => return Err(StorageError::Io(err)),
                };
                if let Err(err) = file.write_all(&bytes).and_then(|()| file.flush()) {
                    let _ = fs::remove_file(&path);
                    return Err(StorageError::Io(err));
                }
                return Ok(PutReceipt {
                    key: norm,
                    etag: Some(etag),
                    bytes_written: len,
                    created: true,
                });
            }

            if let Some(ref expected_etag) = opts.if_match {
                let existing = match fs::read(&path) {
                    Ok(b) => b,
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                        return Err(StorageError::PreconditionFailed { key: norm });
                    }
                    Err(err) => return Err(StorageError::Io(err)),
                };
                let current_etag = compute_etag(&existing);
                if &current_etag != expected_etag {
                    return Err(StorageError::PreconditionFailed { key: norm });
                }
            }

            let created = atomic_write_file(&path, &bytes)?;
            Ok(PutReceipt {
                key: norm,
                etag: Some(etag),
                bytes_written: len,
                created,
            })
        })
        .await
        .map_err(|e| StorageError::Other(format!("local put task panicked: {e}")))?
    }

    async fn exists(&self, key: &str) -> StorageResult<bool> {
        let norm = normalize_object_key(key)?;
        let path = self.object_path(&norm);
        tokio::task::spawn_blocking(move || Ok(path.is_file()))
            .await
            .map_err(|e| StorageError::Other(format!("local exists task panicked: {e}")))?
    }

    async fn list_prefix(&self, prefix: &str) -> StorageResult<Vec<ObjectMeta>> {
        let norm_prefix = normalize_prefix(prefix)?;
        let root = self.root.clone();
        tokio::task::spawn_blocking(move || -> StorageResult<Vec<ObjectMeta>> {
            if !root.exists() {
                return Ok(Vec::new());
            }
            // Start traversal at the deepest parent directory implied by norm_prefix to avoid
            // scanning unrelated subtrees on large vaults.
            let start_dir = if norm_prefix.is_empty() {
                root.clone()
            } else if norm_prefix.ends_with('/') {
                let mut d = root.clone();
                for seg in norm_prefix.trim_end_matches('/').split('/') {
                    d.push(seg);
                }
                d
            } else {
                let mut parts: Vec<&str> = norm_prefix.split('/').collect();
                parts.pop();
                let mut d = root.clone();
                for seg in parts {
                    d.push(seg);
                }
                d
            };

            let mut out = Vec::new();
            if start_dir.is_dir() {
                collect_files_under(&root, &start_dir, &norm_prefix, &mut out)?;
            }
            out.sort_by(|a, b| a.key.cmp(&b.key));
            Ok(out)
        })
        .await
        .map_err(|e| StorageError::Other(format!("local list_prefix task panicked: {e}")))?
    }

    async fn delete(&self, key: &str) -> StorageResult<()> {
        let norm = normalize_object_key(key)?;
        let path = self.object_path(&norm);
        tokio::task::spawn_blocking(move || -> StorageResult<()> {
            match fs::remove_file(&path) {
                Ok(()) => Ok(()),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(err) => Err(StorageError::Io(err)),
            }
        })
        .await
        .map_err(|e| StorageError::Other(format!("local delete task panicked: {e}")))?
    }
}
