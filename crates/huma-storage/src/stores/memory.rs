//! Thread-safe in-memory [`ObjectStore`] implementation with wire-byte & request metrics,
//! optional conditional puts, optional latency injection, and deterministic timestamp control
//! for Phase 2 acceptance tests and benchmarks.

use crate::stores::{normalize_object_key, normalize_prefix, slice_range_bytes};
use crate::{
    ObjectMeta, ObjectPayload, ObjectStore, ProviderStorageQuota, PutOptions, PutReceipt,
    RemoteKind, StorageError, StorageResult, VerifyReport,
};
use chrono::Utc;
use huma_core::hash::sha256_hex;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::RwLock;
use std::time::{Duration, Instant};

#[derive(Debug)]
struct MemoryEntry {
    bytes: Vec<u8>,
    etag: String,
    content_type: Option<String>,
    last_modified: String,
    put_count: u64,
    full_get_count: AtomicU64,
    range_get_count: AtomicU64,
    range_bytes_read: AtomicU64,
}

/// Atomic snapshot of wire & operation metrics recorded by [`InMemoryObjectStore`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MemoryStoreMetrics {
    pub gets: u64,
    pub range_get_calls: u64,
    pub range_bytes_read: u64,
    pub puts: u64,
    pub exists_calls: u64,
    pub list_calls: u64,
    pub deletes: u64,
    pub bytes_uploaded: u64,
    pub bytes_downloaded: u64,
    pub put_conflicts: u64,
    pub conditional_puts: u64,
}

#[derive(Debug, Default)]
struct AtomicMetrics {
    gets: AtomicU64,
    range_get_calls: AtomicU64,
    range_bytes_read: AtomicU64,
    puts: AtomicU64,
    exists_calls: AtomicU64,
    list_calls: AtomicU64,
    deletes: AtomicU64,
    bytes_uploaded: AtomicU64,
    bytes_downloaded: AtomicU64,
    put_conflicts: AtomicU64,
    conditional_puts: AtomicU64,
}

/// Thread-safe `RwLock<BTreeMap>` in-memory [`ObjectStore`] for deterministic high-concurrency
/// Mode A tests, wire-traffic measurements, and benchmarks.
#[derive(Debug)]
pub struct InMemoryObjectStore {
    kind: RemoteKind,
    supports_conditional_put: bool,
    latency: Option<Duration>,
    quota: Option<ProviderStorageQuota>,
    entries: RwLock<BTreeMap<String, MemoryEntry>>,
    metrics: AtomicMetrics,
}

impl Default for InMemoryObjectStore {
    fn default() -> Self {
        Self::new()
    }
}

impl InMemoryObjectStore {
    pub fn new() -> Self {
        Self {
            kind: RemoteKind::Local,
            supports_conditional_put: true,
            latency: None,
            quota: None,
            entries: RwLock::new(BTreeMap::new()),
            metrics: AtomicMetrics::default(),
        }
    }

    pub fn with_kind(mut self, kind: RemoteKind) -> Self {
        self.kind = kind;
        self
    }

    pub fn with_conditional_put(mut self, enabled: bool) -> Self {
        self.supports_conditional_put = enabled;
        self
    }

    pub fn with_latency(mut self, latency: Duration) -> Self {
        self.latency = Some(latency);
        self
    }

    pub fn with_quota(mut self, quota: ProviderStorageQuota) -> Self {
        self.quota = Some(quota);
        self
    }

    /// Returns a point-in-time snapshot of all request and wire-byte counters.
    pub fn metrics(&self) -> MemoryStoreMetrics {
        MemoryStoreMetrics {
            gets: self.metrics.gets.load(Ordering::Relaxed),
            range_get_calls: self.metrics.range_get_calls.load(Ordering::Relaxed),
            range_bytes_read: self.metrics.range_bytes_read.load(Ordering::Relaxed),
            puts: self.metrics.puts.load(Ordering::Relaxed),
            exists_calls: self.metrics.exists_calls.load(Ordering::Relaxed),
            list_calls: self.metrics.list_calls.load(Ordering::Relaxed),
            deletes: self.metrics.deletes.load(Ordering::Relaxed),
            bytes_uploaded: self.metrics.bytes_uploaded.load(Ordering::Relaxed),
            bytes_downloaded: self.metrics.bytes_downloaded.load(Ordering::Relaxed),
            put_conflicts: self.metrics.put_conflicts.load(Ordering::Relaxed),
            conditional_puts: self.metrics.conditional_puts.load(Ordering::Relaxed),
        }
    }

    /// Resets all request and wire-byte counters to zero (without deleting stored objects).
    pub fn reset_metrics(&self) {
        self.metrics.gets.store(0, Ordering::Relaxed);
        self.metrics.range_get_calls.store(0, Ordering::Relaxed);
        self.metrics.range_bytes_read.store(0, Ordering::Relaxed);
        self.metrics.puts.store(0, Ordering::Relaxed);
        self.metrics.exists_calls.store(0, Ordering::Relaxed);
        self.metrics.list_calls.store(0, Ordering::Relaxed);
        self.metrics.deletes.store(0, Ordering::Relaxed);
        self.metrics.bytes_uploaded.store(0, Ordering::Relaxed);
        self.metrics.bytes_downloaded.store(0, Ordering::Relaxed);
        self.metrics.put_conflicts.store(0, Ordering::Relaxed);
        self.metrics.conditional_puts.store(0, Ordering::Relaxed);
        let guard = self.entries.read().expect("InMemoryObjectStore lock poisoned");
        for entry in guard.values() {
            entry.full_get_count.store(0, Ordering::Relaxed);
            entry.range_get_count.store(0, Ordering::Relaxed);
            entry.range_bytes_read.store(0, Ordering::Relaxed);
        }
    }

    /// Overrides the `last_modified` RFC 3339 timestamp of an existing object (for deterministic
    /// GC grace-period tests).
    pub fn set_last_modified(&self, key: &str, rfc3339: impl Into<String>) -> bool {
        let Ok(norm) = normalize_object_key(key) else {
            return false;
        };
        let mut guard = self.entries.write().expect("InMemoryObjectStore lock poisoned");
        if let Some(entry) = guard.get_mut(&norm) {
            entry.last_modified = rfc3339.into();
            true
        } else {
            false
        }
    }

    /// Returns how many times `key` has been written via `put` (useful for dedup verification).
    pub fn put_count_for_key(&self, key: &str) -> u64 {
        let Ok(norm) = normalize_object_key(key) else {
            return 0;
        };
        let guard = self.entries.read().expect("InMemoryObjectStore lock poisoned");
        guard.get(&norm).map(|e| e.put_count).unwrap_or(0)
    }

    /// Returns how many full `get()` reads have occurred on `key`.
    pub fn full_get_count_for_key(&self, key: &str) -> u64 {
        let Ok(norm) = normalize_object_key(key) else {
            return 0;
        };
        let guard = self.entries.read().expect("InMemoryObjectStore lock poisoned");
        guard
            .get(&norm)
            .map(|e| e.full_get_count.load(Ordering::Relaxed))
            .unwrap_or(0)
    }

    /// Returns how many `get_range()` calls have occurred on `key`.
    pub fn range_get_count_for_key(&self, key: &str) -> u64 {
        let Ok(norm) = normalize_object_key(key) else {
            return 0;
        };
        let guard = self.entries.read().expect("InMemoryObjectStore lock poisoned");
        guard
            .get(&norm)
            .map(|e| e.range_get_count.load(Ordering::Relaxed))
            .unwrap_or(0)
    }

    /// Returns total byte count read from `key` via `get_range()`.
    pub fn range_bytes_for_key(&self, key: &str) -> u64 {
        let Ok(norm) = normalize_object_key(key) else {
            return 0;
        };
        let guard = self.entries.read().expect("InMemoryObjectStore lock poisoned");
        guard
            .get(&norm)
            .map(|e| e.range_bytes_read.load(Ordering::Relaxed))
            .unwrap_or(0)
    }

    /// Returns the stored byte size of `key`, if present.
    pub fn object_size(&self, key: &str) -> Option<u64> {
        let norm = normalize_object_key(key).ok()?;
        let guard = self.entries.read().expect("InMemoryObjectStore lock poisoned");
        guard.get(&norm).map(|e| e.bytes.len() as u64)
    }

    /// Returns a snapshot of all currently stored normalized keys.
    pub fn all_keys(&self) -> Vec<String> {
        let guard = self.entries.read().expect("InMemoryObjectStore lock poisoned");
        guard.keys().cloned().collect()
    }

    /// Returns the total byte size of all stored objects currently in memory.
    pub fn total_stored_bytes(&self) -> u64 {
        let guard = self.entries.read().expect("InMemoryObjectStore lock poisoned");
        guard.values().map(|e| e.bytes.len() as u64).sum()
    }

    async fn maybe_sleep(&self) {
        if let Some(delay) = self.latency {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
        }
    }
}

#[async_trait::async_trait]
impl ObjectStore for InMemoryObjectStore {
    fn kind(&self) -> RemoteKind {
        self.kind
    }

    fn supports_conditional_put(&self) -> bool {
        self.supports_conditional_put
    }

    async fn verify(&self) -> StorageResult<VerifyReport> {
        let start = Instant::now();
        self.maybe_sleep().await;
        Ok(VerifyReport {
            ok: true,
            kind: self.kind,
            latency_ms: start.elapsed().as_millis() as u64,
            supports_conditional_put: self.supports_conditional_put,
            details: Some("In-memory object store ready.".to_string()),
        })
    }

    async fn get(&self, key: &str) -> StorageResult<Option<ObjectPayload>> {
        let norm = normalize_object_key(key)?;
        self.maybe_sleep().await;
        self.metrics.gets.fetch_add(1, Ordering::Relaxed);

        let guard = self.entries.read().expect("InMemoryObjectStore lock poisoned");
        let Some(entry) = guard.get(&norm) else {
            return Ok(None);
        };
        entry.full_get_count.fetch_add(1, Ordering::Relaxed);
        self.metrics
            .bytes_downloaded
            .fetch_add(entry.bytes.len() as u64, Ordering::Relaxed);
        Ok(Some(ObjectPayload {
            bytes: entry.bytes.clone(),
            etag: Some(entry.etag.clone()),
            content_type: entry.content_type.clone(),
            last_modified: Some(entry.last_modified.clone()),
        }))
    }

    async fn get_range(
        &self,
        key: &str,
        offset: u64,
        length: u64,
    ) -> StorageResult<Option<Vec<u8>>> {
        let norm = normalize_object_key(key)?;
        self.maybe_sleep().await;
        self.metrics.range_get_calls.fetch_add(1, Ordering::Relaxed);

        let guard = self.entries.read().expect("InMemoryObjectStore lock poisoned");
        let Some(entry) = guard.get(&norm) else {
            return Ok(None);
        };
        let slice = slice_range_bytes(&entry.bytes, offset, length)?;
        let read_len = slice.len() as u64;
        entry.range_get_count.fetch_add(1, Ordering::Relaxed);
        entry.range_bytes_read.fetch_add(read_len, Ordering::Relaxed);
        self.metrics
            .range_bytes_read
            .fetch_add(read_len, Ordering::Relaxed);
        self.metrics
            .bytes_downloaded
            .fetch_add(read_len, Ordering::Relaxed);
        Ok(Some(slice))
    }

    async fn put(&self, key: &str, bytes: Vec<u8>, opts: PutOptions) -> StorageResult<PutReceipt> {
        let norm = normalize_object_key(key)?;
        self.maybe_sleep().await;

        if opts.if_none_match || opts.if_match.is_some() {
            self.metrics.conditional_puts.fetch_add(1, Ordering::Relaxed);
        }

        let len = bytes.len() as u64;
        let etag = format!("\"{}\"", &sha256_hex(&bytes)[..32]);
        let now = Utc::now().to_rfc3339();

        let mut guard = self.entries.write().expect("InMemoryObjectStore lock poisoned");
        let existing = guard.get(&norm);

        if opts.if_none_match && existing.is_some() {
            self.metrics.put_conflicts.fetch_add(1, Ordering::Relaxed);
            return Err(StorageError::PreconditionFailed { key: norm });
        }

        if let Some(ref expected_etag) = opts.if_match {
            match existing {
                Some(entry) if &entry.etag == expected_etag => {}
                _ => {
                    self.metrics.put_conflicts.fetch_add(1, Ordering::Relaxed);
                    return Err(StorageError::PreconditionFailed { key: norm });
                }
            }
        }

        let created = existing.is_none();
        let prev_put_count = existing.map(|e| e.put_count).unwrap_or(0);
        guard.insert(
            norm.clone(),
            MemoryEntry {
                bytes,
                etag: etag.clone(),
                content_type: opts.content_type,
                last_modified: now,
                put_count: prev_put_count + 1,
                full_get_count: AtomicU64::new(0),
                range_get_count: AtomicU64::new(0),
                range_bytes_read: AtomicU64::new(0),
            },
        );
        drop(guard);

        self.metrics.puts.fetch_add(1, Ordering::Relaxed);
        self.metrics.bytes_uploaded.fetch_add(len, Ordering::Relaxed);

        Ok(PutReceipt {
            key: norm,
            etag: Some(etag),
            bytes_written: len,
            created,
        })
    }

    async fn exists(&self, key: &str) -> StorageResult<bool> {
        let norm = normalize_object_key(key)?;
        self.maybe_sleep().await;
        self.metrics.exists_calls.fetch_add(1, Ordering::Relaxed);
        let guard = self.entries.read().expect("InMemoryObjectStore lock poisoned");
        Ok(guard.contains_key(&norm))
    }

    async fn list_prefix(&self, prefix: &str) -> StorageResult<Vec<ObjectMeta>> {
        let norm_prefix = normalize_prefix(prefix)?;
        self.maybe_sleep().await;
        self.metrics.list_calls.fetch_add(1, Ordering::Relaxed);

        let guard = self.entries.read().expect("InMemoryObjectStore lock poisoned");
        let mut out = Vec::new();
        for (k, entry) in guard.range(norm_prefix.clone()..) {
            if !k.starts_with(&norm_prefix) {
                break;
            }
            out.push(ObjectMeta {
                key: k.clone(),
                size_bytes: entry.bytes.len() as u64,
                etag: Some(entry.etag.clone()),
                last_modified: Some(entry.last_modified.clone()),
            });
        }
        Ok(out)
    }

    async fn delete(&self, key: &str) -> StorageResult<()> {
        let norm = normalize_object_key(key)?;
        self.maybe_sleep().await;
        self.metrics.deletes.fetch_add(1, Ordering::Relaxed);
        let mut guard = self.entries.write().expect("InMemoryObjectStore lock poisoned");
        guard.remove(&norm);
        Ok(())
    }

    async fn storage_quota(&self) -> StorageResult<Option<ProviderStorageQuota>> {
        Ok(self.quota.clone())
    }
}
