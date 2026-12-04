//! High-concurrency SQLite [`CatalogStore`] driver (`crates/huma-server/src/store/sqlite.rs`).
//!
//! Designed for single-binary zero-ops teams AND extreme burst concurrency (`1,000+` concurrent
//! HTTP pushes with `< 100ms` P99 latency, zero `SQLITE_BUSY`, zero `server_seq` gaps):
//! - Dedicated OS writer thread executing queued writes in zero-delay micro-batch `IMMEDIATE`
//!   transactions with per-request `SAVEPOINT` isolation and `prepare_cached` statements.
//! - Parallel WAL read-only connection pool for non-blocking pulls, searches, presign presence
//!   checks, audit queries, and trajectory exports (with transparent single-connection routing
//!   when opened in `:memory:` mode).
//! - Built-in FTS5 `trigram` full-text search for Enterprise KMS projects only (strictly
//!   excluding zero-knowledge E2EE projects).

use crate::audit::{compute_audit_entry_hash, AuditLogEntry, NewAuditEntry, AUDIT_GENESIS_HASH};
use crate::auth::{Principal, ProjectScope, RbacGrantRecord, Role, TokenRecord};
use crate::error::{ServerError, ServerResult};
use crate::kms::{KmsKekRecord, KmsKekStatus, CRYPTO_SHREDDED_MARKER};
use crate::presign::ObjectKind;
use crate::sse::SseChangeEvent;
use crate::store::{
    canonical_object_key, event_project_id, CatalogStore, PullQuery, PushCommitInput,
    PushCommitResult, SearchQuery, SearchResponse, ServerSessionSearchHit, ServerTurnSearchHit,
    TrajectoryExportQuery, TrajectoryRecord, TrajectoryTurn,
};
use chrono::{SecondsFormat, Utc};
use huma_core::ids::{ContentHash, HeadId, OrgId, ProjectId, SessionId};
use huma_core::model::{
    EncTier, HwalEvent, HwalEventPayload, KeyScope, TagOp, VaultKeyMeta, VaultKeyStatus,
};
use huma_storage::{PullBatch, PushAck, SyncCursorSet};
use rusqlite::{
    params, params_from_iter, types::Value as SqlValue, Connection, OpenFlags, OptionalExtension,
    Transaction, TransactionBehavior,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use tokio::sync::oneshot;
use uuid::Uuid;

/// Embedded initial SQLite server catalog DDL.
pub const MIGRATION_0001_SERVER_SQLITE: &str =
    include_str!("migrations/0001_server_sqlite.sql");

const DEFAULT_MAX_WRITE_BATCH: usize = 128;

// ---------------------------------------------------------------------------
// Writer Actor Commands & State
// ---------------------------------------------------------------------------

enum DbCommand {
    HealthCheck(oneshot::Sender<ServerResult<()>>),
    UpsertToken(TokenRecord, oneshot::Sender<ServerResult<()>>),
    RevokeTokenByActor(OrgId, String, oneshot::Sender<ServerResult<usize>>),
    UpsertRbacGrant(RbacGrantRecord, oneshot::Sender<ServerResult<()>>),
    RevokeRbacGrant(
        OrgId,
        String,
        String,
        Option<Role>,
        oneshot::Sender<ServerResult<usize>>,
    ),
    SetProjectEncTier(
        OrgId,
        ProjectId,
        Option<String>,
        EncTier,
        oneshot::Sender<ServerResult<()>>,
    ),
    CommitPush(PushCommitInput, oneshot::Sender<ServerResult<PushCommitResult>>),
    EnsureActiveKek(
        OrgId,
        String,
        String,
        oneshot::Sender<ServerResult<KmsKekRecord>>,
    ),
    ShredKek(
        OrgId,
        String,
        String,
        Option<String>,
        oneshot::Sender<ServerResult<bool>>,
    ),
    InsertRotatedVaultKey(
        OrgId,
        VaultKeyMeta,
        oneshot::Sender<ServerResult<Option<String>>>,
    ),
    RevokeVaultKey(OrgId, String, oneshot::Sender<ServerResult<bool>>),
    RevokeKmsPrincipal(
        OrgId,
        String,
        String,
        String,
        Option<String>,
        oneshot::Sender<ServerResult<()>>,
    ),
    AppendAudit(NewAuditEntry, oneshot::Sender<ServerResult<AuditLogEntry>>),
    PutOrGetE2eeVaultKey(
        OrgId,
        String,
        VaultKeyMeta,
        String,
        oneshot::Sender<ServerResult<(VaultKeyMeta, bool)>>,
    ),

    // Read commands (used directly in `:memory:` mode where only 1 connection exists)
    AuthenticateTokenHash(String, oneshot::Sender<ServerResult<Option<Principal>>>),
    GetProjectEncTier(
        OrgId,
        ProjectId,
        oneshot::Sender<ServerResult<Option<EncTier>>>,
    ),
    CheckObjectsPresent(
        OrgId,
        Option<ProjectId>,
        Vec<(ObjectKind, ContentHash)>,
        oneshot::Sender<ServerResult<HashSet<(ObjectKind, ContentHash)>>>,
    ),
    GetE2eeVaultKey(
        OrgId,
        String,
        oneshot::Sender<ServerResult<Option<VaultKeyMeta>>>,
    ),
    PullEvents(PullQuery, oneshot::Sender<ServerResult<PullBatch>>),
    Search(SearchQuery, oneshot::Sender<ServerResult<SearchResponse>>),
    GetKek(
        OrgId,
        String,
        oneshot::Sender<ServerResult<Option<KmsKekRecord>>>,
    ),
    ListVaultKeysForScope(
        OrgId,
        String,
        String,
        oneshot::Sender<ServerResult<Vec<VaultKeyMeta>>>,
    ),
    GetVaultKey(
        OrgId,
        String,
        oneshot::Sender<ServerResult<Option<VaultKeyMeta>>>,
    ),
    IsKmsPrincipalRevoked(
        OrgId,
        String,
        String,
        oneshot::Sender<ServerResult<bool>>,
    ),
    ListAudit(
        OrgId,
        u64,
        usize,
        oneshot::Sender<ServerResult<Vec<AuditLogEntry>>>,
    ),
    ExportTrajectories(
        TrajectoryExportQuery,
        oneshot::Sender<ServerResult<Vec<TrajectoryRecord>>>,
    ),
}

impl DbCommand {
    fn is_write(&self) -> bool {
        matches!(
            self,
            Self::UpsertToken(..)
                | Self::RevokeTokenByActor(..)
                | Self::UpsertRbacGrant(..)
                | Self::RevokeRbacGrant(..)
                | Self::SetProjectEncTier(..)
                | Self::CommitPush(..)
                | Self::EnsureActiveKek(..)
                | Self::ShredKek(..)
                | Self::InsertRotatedVaultKey(..)
                | Self::RevokeVaultKey(..)
                | Self::RevokeKmsPrincipal(..)
                | Self::AppendAudit(..)
                | Self::PutOrGetE2eeVaultKey(..)
        )
    }

    fn fail(self, err: ServerError) {
        match self {
            Self::HealthCheck(tx) => {
                let _ = tx.send(Err(err));
            }
            Self::UpsertToken(_, tx) => {
                let _ = tx.send(Err(err));
            }
            Self::RevokeTokenByActor(_, _, tx) => {
                let _ = tx.send(Err(err));
            }
            Self::UpsertRbacGrant(_, tx) => {
                let _ = tx.send(Err(err));
            }
            Self::RevokeRbacGrant(_, _, _, _, tx) => {
                let _ = tx.send(Err(err));
            }
            Self::SetProjectEncTier(_, _, _, _, tx) => {
                let _ = tx.send(Err(err));
            }
            Self::CommitPush(_, tx) => {
                let _ = tx.send(Err(err));
            }
            Self::EnsureActiveKek(_, _, _, tx) => {
                let _ = tx.send(Err(err));
            }
            Self::ShredKek(_, _, _, _, tx) => {
                let _ = tx.send(Err(err));
            }
            Self::InsertRotatedVaultKey(_, _, tx) => {
                let _ = tx.send(Err(err));
            }
            Self::RevokeVaultKey(_, _, tx) => {
                let _ = tx.send(Err(err));
            }
            Self::RevokeKmsPrincipal(_, _, _, _, _, tx) => {
                let _ = tx.send(Err(err));
            }
            Self::AppendAudit(_, tx) => {
                let _ = tx.send(Err(err));
            }
            Self::PutOrGetE2eeVaultKey(_, _, _, _, tx) => {
                let _ = tx.send(Err(err));
            }
            Self::AuthenticateTokenHash(_, tx) => {
                let _ = tx.send(Err(err));
            }
            Self::GetProjectEncTier(_, _, tx) => {
                let _ = tx.send(Err(err));
            }
            Self::CheckObjectsPresent(_, _, _, tx) => {
                let _ = tx.send(Err(err));
            }
            Self::GetE2eeVaultKey(_, _, tx) => {
                let _ = tx.send(Err(err));
            }
            Self::PullEvents(_, tx) => {
                let _ = tx.send(Err(err));
            }
            Self::Search(_, tx) => {
                let _ = tx.send(Err(err));
            }
            Self::GetKek(_, _, tx) => {
                let _ = tx.send(Err(err));
            }
            Self::ListVaultKeysForScope(_, _, _, tx) => {
                let _ = tx.send(Err(err));
            }
            Self::GetVaultKey(_, _, tx) => {
                let _ = tx.send(Err(err));
            }
            Self::IsKmsPrincipalRevoked(_, _, _, tx) => {
                let _ = tx.send(Err(err));
            }
            Self::ListAudit(_, _, _, tx) => {
                let _ = tx.send(Err(err));
            }
            Self::ExportTrajectories(_, tx) => {
                let _ = tx.send(Err(err));
            }
        }
    }
}

enum DeferredReply {
    Unit(oneshot::Sender<ServerResult<()>>, ServerResult<()>),
    Usize(oneshot::Sender<ServerResult<usize>>, ServerResult<usize>),
    Bool(oneshot::Sender<ServerResult<bool>>, ServerResult<bool>),
    OptString(
        oneshot::Sender<ServerResult<Option<String>>>,
        ServerResult<Option<String>>,
    ),
    Kek(
        oneshot::Sender<ServerResult<KmsKekRecord>>,
        ServerResult<KmsKekRecord>,
    ),
    Audit(
        oneshot::Sender<ServerResult<AuditLogEntry>>,
        ServerResult<AuditLogEntry>,
    ),
    Push(
        oneshot::Sender<ServerResult<PushCommitResult>>,
        ServerResult<PushCommitResult>,
    ),
    E2eeVaultKey(
        oneshot::Sender<ServerResult<(VaultKeyMeta, bool)>>,
        ServerResult<(VaultKeyMeta, bool)>,
    ),
}

impl DeferredReply {
    fn send(self) {
        match self {
            Self::Unit(tx, res) => {
                let _ = tx.send(res);
            }
            Self::Usize(tx, res) => {
                let _ = tx.send(res);
            }
            Self::Bool(tx, res) => {
                let _ = tx.send(res);
            }
            Self::OptString(tx, res) => {
                let _ = tx.send(res);
            }
            Self::Kek(tx, res) => {
                let _ = tx.send(res);
            }
            Self::Audit(tx, res) => {
                let _ = tx.send(res);
            }
            Self::Push(tx, res) => {
                let _ = tx.send(res);
            }
            Self::E2eeVaultKey(tx, res) => {
                let _ = tx.send(res);
            }
        }
    }

    fn fail(self, msg: &str) {
        let err = ServerError::Database(msg.to_string());
        match self {
            Self::Unit(tx, _) => {
                let _ = tx.send(Err(err));
            }
            Self::Usize(tx, _) => {
                let _ = tx.send(Err(err));
            }
            Self::Bool(tx, _) => {
                let _ = tx.send(Err(err));
            }
            Self::OptString(tx, _) => {
                let _ = tx.send(Err(err));
            }
            Self::Kek(tx, _) => {
                let _ = tx.send(Err(err));
            }
            Self::Audit(tx, _) => {
                let _ = tx.send(Err(err));
            }
            Self::Push(tx, _) => {
                let _ = tx.send(Err(err));
            }
            Self::E2eeVaultKey(tx, _) => {
                let _ = tx.send(Err(err));
            }
        }
    }
}

/// In-memory sequence and audit-tip cache owned exclusively by the dedicated writer thread.
struct WriterSeqState {
    last_sync_seq: u64,
    sync_seq_dirty: bool,
    /// Per-org `(last_audit_seq, last_entry_hash)` cached in memory to avoid extra tip SELECTs.
    audit_tips: HashMap<String, (u64, String)>,
}

impl WriterSeqState {
    fn load(conn: &Connection) -> ServerResult<Self> {
        let last_sync_seq: i64 = conn
            .query_row(
                "SELECT last_seq FROM server_sequences WHERE scope_key = 'sync_seq'",
                [],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0);
        Ok(Self {
            last_sync_seq: last_sync_seq.max(0) as u64,
            sync_seq_dirty: false,
            audit_tips: HashMap::new(),
        })
    }

    fn next_sync_seq(&mut self) -> u64 {
        self.last_sync_seq = self.last_sync_seq.saturating_add(1);
        self.sync_seq_dirty = true;
        self.last_sync_seq
    }

    fn flush_sync_seq(&mut self, tx: &Transaction<'_>) -> ServerResult<()> {
        if self.sync_seq_dirty {
            let mut stmt = tx.prepare_cached(
                "UPDATE server_sequences SET last_seq = ?1 WHERE scope_key = 'sync_seq'",
            )?;
            stmt.execute(params![self.last_sync_seq as i64])?;
            self.sync_seq_dirty = false;
        }
        Ok(())
    }

    fn append_audit_in_tx(
        &mut self,
        tx: &Transaction<'_>,
        entry: NewAuditEntry,
    ) -> ServerResult<AuditLogEntry> {
        let (prev_seq, prev_hash) = if let Some(cached) = self.audit_tips.get(&entry.org_id) {
            cached.clone()
        } else {
            let mut stmt = tx.prepare_cached(
                "SELECT seq, entry_hash FROM server_audit_log \
                 WHERE org_id = ?1 ORDER BY seq DESC LIMIT 1",
            )?;
            let found: Option<(i64, String)> = stmt
                .query_row(params![&entry.org_id], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?;
            match found {
                Some((s, h)) => (s.max(0) as u64, h),
                None => (0, AUDIT_GENESIS_HASH.to_string()),
            }
        };

        let seq = prev_seq.saturating_add(1);
        let entry_hash = compute_audit_entry_hash(
            seq,
            &prev_hash,
            &entry.org_id,
            &entry.actor_id,
            &entry.action,
            &entry.resource_type,
            &entry.resource_id,
            &entry.outcome,
            &entry.details_json,
            &entry.created_at,
        );

        let mut ins = tx.prepare_cached(
            "INSERT INTO server_audit_log \
             (org_id, seq, actor_id, action, resource_type, resource_id, outcome, details_json, created_at, prev_hash, entry_hash) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        )?;
        ins.execute(params![
            &entry.org_id,
            seq as i64,
            &entry.actor_id,
            &entry.action,
            &entry.resource_type,
            &entry.resource_id,
            &entry.outcome,
            &entry.details_json,
            &entry.created_at,
            &prev_hash,
            &entry_hash,
        ])?;

        self.audit_tips
            .insert(entry.org_id.clone(), (seq, entry_hash.clone()));

        Ok(AuditLogEntry {
            seq,
            org_id: entry.org_id,
            actor_id: entry.actor_id,
            action: entry.action,
            resource_type: entry.resource_type,
            resource_id: entry.resource_id,
            outcome: entry.outcome,
            details_json: entry.details_json,
            created_at: entry.created_at,
            prev_hash,
            entry_hash,
        })
    }
}

// ---------------------------------------------------------------------------
// SqliteCatalogStore
// ---------------------------------------------------------------------------

/// High-concurrency SQLite WAL + FTS5 [`CatalogStore`].
pub struct SqliteCatalogStore {
    writer_tx: mpsc::Sender<DbCommand>,
    /// Parallel WAL read-only connections for file-backed DBs (`None` in `:memory:` mode).
    readers: Option<Arc<ReaderPool>>,
    _path: Option<PathBuf>,
}

struct ReaderPool {
    conns: Vec<Mutex<Connection>>,
    next: AtomicUsize,
}

impl ReaderPool {
    fn open(path: &Path, size: usize) -> ServerResult<Self> {
        let count = size.clamp(1, 32);
        let mut conns = Vec::with_capacity(count);
        for _ in 0..count {
            let conn = Connection::open_with_flags(
                path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            apply_ro_pragmas(&conn)?;
            conns.push(Mutex::new(conn));
        }
        Ok(Self {
            conns,
            next: AtomicUsize::new(0),
        })
    }

    async fn with_conn<F, R>(self: &Arc<Self>, f: F) -> ServerResult<R>
    where
        F: FnOnce(&Connection) -> ServerResult<R> + Send + 'static,
        R: Send + 'static,
    {
        let pool = Arc::clone(self);
        tokio::task::spawn_blocking(move || {
            let idx = pool.next.fetch_add(1, Ordering::Relaxed) % pool.conns.len();
            let guard = pool.conns[idx]
                .lock()
                .map_err(|_| ServerError::Database("SQLite reader lock poisoned".to_string()))?;
            f(&guard)
        })
        .await
        .map_err(|e| ServerError::Internal(format!("SQLite reader task panicked: {e}")))?
    }
}

impl SqliteCatalogStore {
    /// Opens (or creates) a file-backed SQLite WAL catalog database with a parallel reader pool
    /// and a dedicated group-committing writer thread.
    pub fn open(
        path: impl AsRef<Path>,
        reader_pool_size: usize,
        max_write_batch: usize,
    ) -> ServerResult<Self> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|e| {
                    ServerError::Database(format!(
                        "failed to create parent dir for SQLite DB '{}': {e}",
                        path.display()
                    ))
                })?;
            }
        }

        let conn = Connection::open(&path)?;
        apply_rw_pragmas(&conn)?;
        run_migrations(&conn)?;

        let readers = Arc::new(ReaderPool::open(&path, reader_pool_size)?);
        let writer_tx = spawn_writer_thread(conn, max_write_batch.max(1))?;

        Ok(Self {
            writer_tx,
            readers: Some(readers),
            _path: Some(path),
        })
    }

    /// Opens an in-memory SQLite catalog database (ideal for fast unit & integration tests).
    pub fn open_in_memory() -> ServerResult<Self> {
        let conn = Connection::open_in_memory()?;
        apply_rw_pragmas(&conn)?;
        run_migrations(&conn)?;
        let writer_tx = spawn_writer_thread(conn, DEFAULT_MAX_WRITE_BATCH)?;

        Ok(Self {
            writer_tx,
            readers: None,
            _path: None,
        })
    }

    async fn send_cmd<T>(
        &self,
        make: impl FnOnce(oneshot::Sender<ServerResult<T>>) -> DbCommand,
    ) -> ServerResult<T> {
        let (tx, rx) = oneshot::channel();
        self.writer_tx
            .send(make(tx))
            .map_err(|_| ServerError::Database("SQLite writer thread stopped".to_string()))?;
        rx.await
            .map_err(|_| ServerError::Database("SQLite writer dropped reply channel".to_string()))?
    }
}

fn apply_rw_pragmas(conn: &Connection) -> ServerResult<()> {
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 10000;
         PRAGMA temp_store = MEMORY;
         PRAGMA cache_size = -64000;
         PRAGMA wal_autocheckpoint = 4000;",
    )?;
    Ok(())
}

fn apply_ro_pragmas(conn: &Connection) -> ServerResult<()> {
    conn.execute_batch(
        "PRAGMA query_only = ON;
         PRAGMA busy_timeout = 10000;
         PRAGMA temp_store = MEMORY;
         PRAGMA cache_size = -16000;",
    )?;
    Ok(())
}

fn run_migrations(conn: &Connection) -> ServerResult<()> {
    conn.execute_batch(MIGRATION_0001_SERVER_SQLITE)?;
    conn.execute(
        "INSERT OR IGNORE INTO server_schema_migrations(version, applied_at) VALUES (1, ?1)",
        params![now_iso8601_utc()],
    )?;
    Ok(())
}

fn spawn_writer_thread(
    mut conn: Connection,
    max_write_batch: usize,
) -> ServerResult<mpsc::Sender<DbCommand>> {
    let mut seq_state = WriterSeqState::load(&conn)?;
    let (tx, rx) = mpsc::channel::<DbCommand>();

    thread::Builder::new()
        .name("huma-sqlite-writer".to_string())
        .spawn(move || {
            let mut pending: Option<DbCommand> = None;

            loop {
                let first = match pending.take() {
                    Some(cmd) => cmd,
                    None => match rx.recv() {
                        Ok(cmd) => cmd,
                        Err(_) => break,
                    },
                };

                if !first.is_write() {
                    execute_read_command(&conn, first);
                    continue;
                }

                // Micro-batch zero-delay group commit: drain already-queued writes immediately.
                let mut write_batch = Vec::with_capacity(max_write_batch.min(128));
                write_batch.push(first);
                while write_batch.len() < max_write_batch {
                    match rx.try_recv() {
                        Ok(cmd) if cmd.is_write() => write_batch.push(cmd),
                        Ok(read_cmd) => {
                            pending = Some(read_cmd);
                            break;
                        }
                        Err(_) => break,
                    }
                }

                execute_write_batch(&mut conn, &mut seq_state, write_batch);
            }
        })
        .map_err(|e| ServerError::Internal(format!("failed spawning SQLite writer thread: {e}")))?;

    Ok(tx)
}

fn execute_write_batch(
    conn: &mut Connection,
    seq_state: &mut WriterSeqState,
    batch: Vec<DbCommand>,
) {
    let tx = match conn.transaction_with_behavior(TransactionBehavior::Immediate) {
        Ok(tx) => tx,
        Err(e) => {
            let msg = format!("failed starting SQLite IMMEDIATE transaction: {e}");
            for cmd in batch {
                cmd.fail(ServerError::Database(msg.clone()));
            }
            return;
        }
    };

    let mut replies = Vec::with_capacity(batch.len());

    for cmd in batch {
        let saved_sync_seq = seq_state.last_sync_seq;
        let saved_dirty = seq_state.sync_seq_dirty;

        if let Err(e) = tx.execute_batch("SAVEPOINT sp_item") {
            cmd.fail(ServerError::Database(format!("SAVEPOINT failed: {e}")));
            continue;
        }

        let (reply, succeeded) = apply_write_command(&tx, seq_state, cmd);
        if succeeded {
            if let Err(e) = tx.execute_batch("RELEASE SAVEPOINT sp_item") {
                seq_state.last_sync_seq = saved_sync_seq;
                seq_state.sync_seq_dirty = saved_dirty;
                seq_state.audit_tips.clear();
                let _ = tx.execute_batch("ROLLBACK TO SAVEPOINT sp_item; RELEASE SAVEPOINT sp_item");
                reply.fail(&format!("RELEASE SAVEPOINT failed: {e}"));
            } else {
                replies.push(reply);
            }
        } else {
            seq_state.last_sync_seq = saved_sync_seq;
            seq_state.sync_seq_dirty = saved_dirty;
            seq_state.audit_tips.clear();
            let _ = tx.execute_batch("ROLLBACK TO SAVEPOINT sp_item; RELEASE SAVEPOINT sp_item");
            replies.push(reply);
        }
    }

    if let Err(e) = seq_state.flush_sync_seq(&tx) {
        let msg = format!("failed flushing sync_seq: {e}");
        drop(tx);
        if let Ok(reloaded) = WriterSeqState::load(conn) {
            *seq_state = reloaded;
        }
        for r in replies {
            r.fail(&msg);
        }
        return;
    }

    if let Err(e) = tx.commit() {
        let msg = format!("SQLite batch commit failed: {e}");
        if let Ok(reloaded) = WriterSeqState::load(conn) {
            *seq_state = reloaded;
        }
        for r in replies {
            r.fail(&msg);
        }
        return;
    }

    for r in replies {
        r.send();
    }
}

fn apply_write_command(
    tx: &Transaction<'_>,
    seq_state: &mut WriterSeqState,
    cmd: DbCommand,
) -> (DeferredReply, bool) {
    match cmd {
        DbCommand::UpsertToken(rec, reply_tx) => {
            let res = exec_upsert_token(tx, &rec);
            let ok = res.is_ok();
            (DeferredReply::Unit(reply_tx, res), ok)
        }
        DbCommand::RevokeTokenByActor(org_id, actor_id, reply_tx) => {
            let res = exec_revoke_token_by_actor(tx, &org_id, &actor_id);
            let ok = res.is_ok();
            (DeferredReply::Usize(reply_tx, res), ok)
        }
        DbCommand::UpsertRbacGrant(grant, reply_tx) => {
            let res = exec_upsert_rbac_grant(tx, &grant);
            let ok = res.is_ok();
            (DeferredReply::Unit(reply_tx, res), ok)
        }
        DbCommand::RevokeRbacGrant(org_id, actor_id, project_id, role, reply_tx) => {
            let res = exec_revoke_rbac_grant(tx, &org_id, &actor_id, &project_id, role);
            let ok = res.is_ok();
            (DeferredReply::Usize(reply_tx, res), ok)
        }
        DbCommand::SetProjectEncTier(org_id, project_id, name, enc_tier, reply_tx) => {
            let res = exec_set_project_enc_tier(tx, &org_id, &project_id, name.as_deref(), enc_tier);
            let ok = res.is_ok();
            (DeferredReply::Unit(reply_tx, res), ok)
        }
        DbCommand::CommitPush(input, reply_tx) => {
            let res = exec_commit_push(tx, seq_state, input);
            let ok = res.is_ok();
            (DeferredReply::Push(reply_tx, res), ok)
        }
        DbCommand::EnsureActiveKek(org_id, kek_ref, mat, reply_tx) => {
            let res = exec_ensure_active_kek(tx, &org_id, &kek_ref, &mat);
            let ok = res.is_ok();
            (DeferredReply::Kek(reply_tx, res), ok)
        }
        DbCommand::ShredKek(org_id, kek_ref, _actor, _reason, reply_tx) => {
            let res = exec_shred_kek(tx, &org_id, &kek_ref);
            let ok = res.is_ok();
            (DeferredReply::Bool(reply_tx, res), ok)
        }
        DbCommand::InsertRotatedVaultKey(org_id, meta, reply_tx) => {
            let res = exec_insert_rotated_vault_key(tx, &org_id, &meta);
            let ok = res.is_ok();
            (DeferredReply::OptString(reply_tx, res), ok)
        }
        DbCommand::RevokeVaultKey(org_id, key_id, reply_tx) => {
            let res = exec_revoke_vault_key(tx, &org_id, &key_id);
            let ok = res.is_ok();
            (DeferredReply::Bool(reply_tx, res), ok)
        }
        DbCommand::RevokeKmsPrincipal(org_id, actor_id, kek_ref, revoked_by, reason, reply_tx) => {
            let res = exec_revoke_kms_principal(
                tx,
                &org_id,
                &actor_id,
                &kek_ref,
                &revoked_by,
                reason.as_deref(),
            );
            let ok = res.is_ok();
            (DeferredReply::Unit(reply_tx, res), ok)
        }
        DbCommand::AppendAudit(entry, reply_tx) => {
            let res = seq_state.append_audit_in_tx(tx, entry);
            let ok = res.is_ok();
            (DeferredReply::Audit(reply_tx, res), ok)
        }
        DbCommand::PutOrGetE2eeVaultKey(org_id, scope_key, meta, actor_id, reply_tx) => {
            let res = exec_put_or_get_e2ee_vault_key(tx, &org_id, &scope_key, &meta, &actor_id);
            let ok = res.is_ok();
            (DeferredReply::E2eeVaultKey(reply_tx, res), ok)
        }
        _ => unreachable!("non-write command passed to apply_write_command"),
    }
}

fn execute_read_command(conn: &Connection, cmd: DbCommand) {
    match cmd {
        DbCommand::HealthCheck(tx) => {
            let _ = tx.send(query_health_check(conn));
        }
        DbCommand::AuthenticateTokenHash(hash, tx) => {
            let _ = tx.send(query_authenticate_token_hash(conn, &hash));
        }
        DbCommand::GetProjectEncTier(org_id, project_id, tx) => {
            let _ = tx.send(query_get_project_enc_tier(conn, &org_id, &project_id));
        }
        DbCommand::CheckObjectsPresent(org_id, project_id, items, tx) => {
            let _ = tx.send(query_check_objects_present(
                conn,
                &org_id,
                project_id.as_ref(),
                &items,
            ));
        }
        DbCommand::GetE2eeVaultKey(org_id, scope_key, tx) => {
            let _ = tx.send(query_get_e2ee_vault_key(conn, &org_id, &scope_key));
        }
        DbCommand::PullEvents(query, tx) => {
            let _ = tx.send(query_pull_events(conn, &query));
        }
        DbCommand::Search(query, tx) => {
            let _ = tx.send(query_search(conn, &query));
        }
        DbCommand::GetKek(org_id, kek_ref, tx) => {
            let _ = tx.send(query_get_kek(conn, &org_id, &kek_ref));
        }
        DbCommand::ListVaultKeysForScope(org_id, scope_type, scope_id, tx) => {
            let _ = tx.send(query_list_vault_keys_for_scope(
                conn,
                &org_id,
                &scope_type,
                &scope_id,
            ));
        }
        DbCommand::GetVaultKey(org_id, key_id, tx) => {
            let _ = tx.send(query_get_vault_key(conn, &org_id, &key_id));
        }
        DbCommand::IsKmsPrincipalRevoked(org_id, actor_id, kek_ref, tx) => {
            let _ = tx.send(query_is_kms_principal_revoked(
                conn, &org_id, &actor_id, &kek_ref,
            ));
        }
        DbCommand::ListAudit(org_id, after_seq, limit, tx) => {
            let _ = tx.send(query_list_audit(conn, &org_id, after_seq, limit));
        }
        DbCommand::ExportTrajectories(query, tx) => {
            let _ = tx.send(query_export_trajectories(conn, &query));
        }
        _ => unreachable!("write command passed to execute_read_command"),
    }
}

// ---------------------------------------------------------------------------
// Write Implementations (Transactional, Cached Prepared Statements)
// ---------------------------------------------------------------------------

fn exec_upsert_token(tx: &Transaction<'_>, rec: &TokenRecord) -> ServerResult<()> {
    let roles_json = serde_json::to_string(&rec.roles)?;
    let mut stmt = tx.prepare_cached(
        "INSERT INTO server_tokens (token_hash, actor_id, org_id, roles_json, revoked, created_at, revoked_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
         ON CONFLICT(token_hash) DO UPDATE SET \
           actor_id = excluded.actor_id, \
           org_id = excluded.org_id, \
           roles_json = excluded.roles_json, \
           revoked = excluded.revoked, \
           revoked_at = excluded.revoked_at",
    )?;
    stmt.execute(params![
        &rec.token_hash,
        &rec.actor_id,
        rec.org_id.as_str(),
        &roles_json,
        i64::from(rec.revoked),
        &rec.created_at,
        &rec.revoked_at,
    ])?;
    Ok(())
}

fn exec_revoke_token_by_actor(
    tx: &Transaction<'_>,
    org_id: &OrgId,
    actor_id: &str,
) -> ServerResult<usize> {
    let now = now_iso8601_utc();
    let mut stmt = tx.prepare_cached(
        "UPDATE server_tokens SET revoked = 1, revoked_at = ?1 \
         WHERE org_id = ?2 AND actor_id = ?3 AND revoked = 0",
    )?;
    let changed = stmt.execute(params![&now, org_id.as_str(), actor_id])?;
    Ok(changed)
}

fn exec_upsert_rbac_grant(tx: &Transaction<'_>, grant: &RbacGrantRecord) -> ServerResult<()> {
    let mut stmt = tx.prepare_cached(
        "INSERT INTO server_rbac_grants (org_id, actor_id, project_id, role, revoked, granted_by, created_at, revoked_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) \
         ON CONFLICT(org_id, actor_id, project_id, role) DO UPDATE SET \
           revoked = excluded.revoked, \
           granted_by = excluded.granted_by, \
           revoked_at = excluded.revoked_at",
    )?;
    stmt.execute(params![
        grant.org_id.as_str(),
        &grant.actor_id,
        &grant.project_id,
        grant.role.as_str(),
        i64::from(grant.revoked),
        &grant.granted_by,
        &grant.created_at,
        &grant.revoked_at,
    ])?;
    Ok(())
}

fn exec_revoke_rbac_grant(
    tx: &Transaction<'_>,
    org_id: &OrgId,
    actor_id: &str,
    project_id: &str,
    role: Option<Role>,
) -> ServerResult<usize> {
    let now = now_iso8601_utc();
    let changed = if let Some(r) = role {
        let mut stmt = tx.prepare_cached(
            "UPDATE server_rbac_grants SET revoked = 1, revoked_at = ?1 \
             WHERE org_id = ?2 AND actor_id = ?3 AND project_id = ?4 AND role = ?5 AND revoked = 0",
        )?;
        stmt.execute(params![&now, org_id.as_str(), actor_id, project_id, r.as_str()])?
    } else {
        let mut stmt = tx.prepare_cached(
            "UPDATE server_rbac_grants SET revoked = 1, revoked_at = ?1 \
             WHERE org_id = ?2 AND actor_id = ?3 AND project_id = ?4 AND revoked = 0",
        )?;
        stmt.execute(params![&now, org_id.as_str(), actor_id, project_id])?
    };
    Ok(changed)
}

fn exec_set_project_enc_tier(
    tx: &Transaction<'_>,
    org_id: &OrgId,
    project_id: &ProjectId,
    name: Option<&str>,
    enc_tier: EncTier,
) -> ServerResult<()> {
    let now = now_iso8601_utc();
    let project_name = name.unwrap_or(project_id.as_str());
    let mut stmt = tx.prepare_cached(
        "INSERT INTO server_projects \
         (org_id, project_id, name, name_hlc, project_kind, harnesses_json, enc_tier, created_at, updated_hlc) \
         VALUES (?1, ?2, ?3, '', 'git', '[]', ?4, ?5, '') \
         ON CONFLICT(org_id, project_id) DO UPDATE SET \
           enc_tier = excluded.enc_tier, \
           name = CASE WHEN ?6 IS NOT NULL THEN excluded.name ELSE server_projects.name END",
    )?;
    stmt.execute(params![
        org_id.as_str(),
        project_id.as_str(),
        project_name,
        enc_tier.as_str(),
        &now,
        name,
    ])?;

    // Defense-in-depth Zero-Knowledge Privacy Guard: if switched to an E2EE tier, purge any FTS/turn rows.
    if enc_tier != EncTier::EnterpriseKms {
        let mut del_s = tx.prepare_cached(
            "DELETE FROM server_fts_sessions WHERE org_id = ?1 AND project_id = ?2",
        )?;
        del_s.execute(params![org_id.as_str(), project_id.as_str()])?;
        let mut del_t = tx.prepare_cached(
            "DELETE FROM server_fts_turns WHERE org_id = ?1 AND project_id = ?2",
        )?;
        del_t.execute(params![org_id.as_str(), project_id.as_str()])?;
        let mut del_turns = tx.prepare_cached(
            "DELETE FROM server_turns WHERE org_id = ?1 AND project_id = ?2",
        )?;
        del_turns.execute(params![org_id.as_str(), project_id.as_str()])?;
    }
    Ok(())
}

fn ensure_project_row_in_tx(
    tx: &Transaction<'_>,
    org_id: &OrgId,
    project_id: &ProjectId,
    hlc: &str,
    enc_tier: Option<EncTier>,
    now: &str,
) -> ServerResult<EncTier> {
    let tier_for_insert = enc_tier.unwrap_or(EncTier::EnterpriseKms);
    // NEVER overwrite an existing server_projects.enc_tier on push (prevents E2EE downgrade
    // & OrgAdmin RBAC bypass). Existing tier changes are restricted to OrgAdmin via POST /v2/admin/projects.
    let mut stmt = tx.prepare_cached(
        "INSERT INTO server_projects \
         (org_id, project_id, name, name_hlc, project_kind, harnesses_json, enc_tier, created_at, updated_hlc) \
         VALUES (?1, ?2, ?3, ?4, 'git', '[]', ?5, ?6, ?4) \
         ON CONFLICT(org_id, project_id) DO UPDATE SET \
           updated_hlc = CASE WHEN excluded.updated_hlc > server_projects.updated_hlc \
                              THEN excluded.updated_hlc ELSE server_projects.updated_hlc END \
         RETURNING enc_tier",
    )?;
    let raw: String = stmt.query_row(
        params![
            org_id.as_str(),
            project_id.as_str(),
            project_id.as_str(),
            hlc,
            tier_for_insert.as_str(),
            now,
        ],
        |r| r.get(0),
    )?;
    let stored_tier = EncTier::from_str(&raw)?;
    if let Some(requested_tier) = enc_tier {
        if requested_tier != stored_tier {
            return Err(ServerError::Conflict(format!(
                "ENC_TIER_MISMATCH: project '{}' uses '{}' and cannot be pushed with '{}'; OrgAdmin must update via POST /v2/admin/projects",
                project_id, stored_tier, requested_tier
            )));
        }
    }
    Ok(stored_tier)
}

fn exec_commit_push(
    tx: &Transaction<'_>,
    seq_state: &mut WriterSeqState,
    input: PushCommitInput,
) -> ServerResult<PushCommitResult> {
    if input.events.is_empty() && input.objects.is_empty() && input.searchable_turns.is_empty() {
        return Err(ServerError::BadRequest(
            "push batch cannot be completely empty".to_string(),
        ));
    }

    let now = now_iso8601_utc();

    // Check idempotent replay: if every event_id already exists for this org, return existing seq.
    if !input.events.is_empty() {
        let mut check_stmt = tx.prepare_cached(
            "SELECT server_seq FROM server_events WHERE event_id = ?1 AND org_id = ?2",
        )?;
        let mut all_existing = true;
        let mut existing_max_seq: u64 = 0;
        for ev in &input.events {
            let found: Option<i64> = check_stmt
                .query_row(params![ev.event_id.to_string(), input.org_id.as_str()], |r| {
                    r.get(0)
                })
                .optional()?;
            if let Some(s) = found {
                existing_max_seq = existing_max_seq.max(s.max(0) as u64);
            } else {
                all_existing = false;
                break;
            }
        }
        if all_existing && input.objects.is_empty() && input.searchable_turns.is_empty() {
            return Ok(PushCommitResult {
                ack: PushAck {
                    accepted_event_ids: input.events.iter().map(|e| e.event_id).collect(),
                    cursor_value: existing_max_seq.to_string(),
                    server_seq: Some(existing_max_seq),
                    deduped_objects: 0,
                },
                sse_events: Vec::new(),
                audit_seq: 0,
            });
        }
    }

    let server_seq = seq_state.next_sync_seq();
    let mut accepted_event_ids: Vec<Uuid> = Vec::with_capacity(input.events.len());
    let mut sse_events: Vec<SseChangeEvent> = Vec::with_capacity(input.events.len());
    let mut objects_to_register: Vec<(ObjectKind, ContentHash, u64, Option<String>, ProjectId)> =
        Vec::new();
    let mut touched_projects: HashSet<String> = HashSet::new();

    for (ord, ev) in input.events.iter().enumerate() {
        let hlc_str = ev.hlc.encode();
        let ev_project_id = match event_project_id(ev) {
            Some(pid) => {
                if !input.write_scope.allows(pid.as_str()) {
                    return Err(ServerError::Forbidden(format!(
                        "actor '{}' lacks write permission for project '{}' in org '{}'",
                        input.actor_id, pid, input.org_id
                    )));
                }
                // Guard against cross-project session hijacking when referencing an existing session.
                if let HwalEventPayload::SessionUpsert { session_id, .. }
                | HwalEventPayload::HeadAdvance { session_id, .. } = &ev.payload
                {
                    let sid_str = session_id.to_string();
                    let mut q = tx.prepare_cached(
                        "SELECT project_id FROM server_sessions \
                         WHERE org_id = ?1 AND session_id = ?2 AND project_id != ?3 LIMIT 1",
                    )?;
                    if let Some(existing_pid) = q
                        .query_row(params![input.org_id.as_str(), &sid_str, pid.as_str()], |r| {
                            r.get::<_, String>(0)
                        })
                        .optional()?
                    {
                        if !input.write_scope.allows(&existing_pid) || !input.is_org_admin {
                            return Err(ServerError::Forbidden(format!(
                                "cross-project RBAC violation: session '{}' belongs to project '{}', cannot write under project '{}'",
                                sid_str, existing_pid, pid
                            )));
                        }
                    }
                }
                pid.clone()
            }
            None => {
                // TagDelta: resolve session_id -> project_id (from server_sessions or existing tags)
                // and enforce BOTH write_scope authorization AND req.project_id match for non-OrgAdmin!
                let session_id = match &ev.payload {
                    HwalEventPayload::TagDelta { session_id, .. } => session_id.to_string(),
                    _ => unreachable!(),
                };
                let mut q_sess = tx.prepare_cached(
                    "SELECT project_id FROM server_sessions WHERE org_id = ?1 AND session_id = ?2 LIMIT 1",
                )?;
                let found_sess: Option<String> = q_sess
                    .query_row(params![input.org_id.as_str(), &session_id], |r| r.get(0))
                    .optional()?;
                let found = match found_sess {
                    Some(pid) => Some(pid),
                    None => {
                        let mut q_tag = tx.prepare_cached(
                            "SELECT project_id FROM server_session_tags WHERE org_id = ?1 AND session_id = ?2 LIMIT 1",
                        )?;
                        q_tag
                            .query_row(params![input.org_id.as_str(), &session_id], |r| r.get(0))
                            .optional()?
                    }
                };
                let resolved_pid = match found {
                    Some(pid_str) => ProjectId::new(pid_str)?,
                    None => input.default_project_id.clone().ok_or_else(|| {
                        ServerError::BadRequest(format!(
                            "tag_delta for unknown session '{session_id}' requires top-level projectId"
                        ))
                    })?,
                };
                if !input.write_scope.allows(resolved_pid.as_str()) {
                    return Err(ServerError::Forbidden(format!(
                        "actor '{}' lacks write permission for session '{}' in project '{}' (org '{}')",
                        input.actor_id, session_id, resolved_pid, input.org_id
                    )));
                }
                if !input.is_org_admin {
                    match input.default_project_id.as_ref() {
                        Some(req_pid) if req_pid == &resolved_pid => {}
                        _ => {
                            return Err(ServerError::Forbidden(format!(
                                "cross-project tag_delta rejected: session '{}' belongs to project '{}', not requested projectId",
                                session_id, resolved_pid
                            )));
                        }
                    }
                }
                resolved_pid
            }
        };

        touched_projects.insert(ev_project_id.to_string());
        let project_tier = ensure_project_row_in_tx(
            tx,
            &input.org_id,
            &ev_project_id,
            &hlc_str,
            input.enc_tier,
            &now,
        )?;

        let (session_id_opt, head_id_opt) = match &ev.payload {
            HwalEventPayload::ProjectUpsert {
                project_id,
                name,
                project_kind,
                git_root_commit,
                git_remote_url,
                harnesses,
                created_at,
                ..
            } => {
                let harnesses_json = serde_json::to_string(harnesses)?;
                let mut stmt = tx.prepare_cached(
                    "INSERT INTO server_projects \
                     (org_id, project_id, name, name_hlc, project_kind, git_root_commit, git_remote_url, harnesses_json, enc_tier, created_at, updated_hlc) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?4) \
                     ON CONFLICT(org_id, project_id) DO UPDATE SET \
                       name = CASE WHEN excluded.name_hlc >= server_projects.name_hlc THEN excluded.name ELSE server_projects.name END, \
                       name_hlc = CASE WHEN excluded.name_hlc >= server_projects.name_hlc THEN excluded.name_hlc ELSE server_projects.name_hlc END, \
                       project_kind = excluded.project_kind, \
                       git_root_commit = COALESCE(excluded.git_root_commit, server_projects.git_root_commit), \
                       git_remote_url = COALESCE(excluded.git_remote_url, server_projects.git_remote_url), \
                       harnesses_json = excluded.harnesses_json, \
                       updated_hlc = CASE WHEN excluded.updated_hlc > server_projects.updated_hlc THEN excluded.updated_hlc ELSE server_projects.updated_hlc END",
                )?;
                stmt.execute(params![
                    input.org_id.as_str(),
                    project_id.as_str(),
                    name,
                    &hlc_str,
                    project_kind.as_str(),
                    git_root_commit,
                    git_remote_url,
                    &harnesses_json,
                    project_tier.as_str(),
                    created_at,
                ])?;
                (None, None)
            }
            HwalEventPayload::SessionUpsert {
                project_id,
                session_id,
                display_slug,
                title,
                origin_harness,
                origin_conversation_id,
                origin_device_id,
                visibility,
                archived,
                created_at,
            } => {
                let sid_str = session_id.to_string();
                let mut stmt = tx.prepare_cached(
                    "INSERT INTO server_sessions \
                     (org_id, project_id, session_id, display_slug, title, title_hlc, origin_harness, origin_conversation_id, origin_device_id, visibility, archived, created_at, updated_hlc) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?6) \
                     ON CONFLICT(org_id, project_id, session_id) DO UPDATE SET \
                       display_slug = CASE WHEN excluded.title_hlc >= server_sessions.title_hlc THEN excluded.display_slug ELSE server_sessions.display_slug END, \
                       title = CASE WHEN excluded.title_hlc >= server_sessions.title_hlc THEN excluded.title ELSE server_sessions.title END, \
                       title_hlc = CASE WHEN excluded.title_hlc >= server_sessions.title_hlc THEN excluded.title_hlc ELSE server_sessions.title_hlc END, \
                       visibility = excluded.visibility, \
                       archived = excluded.archived, \
                       updated_hlc = CASE WHEN excluded.updated_hlc > server_sessions.updated_hlc THEN excluded.updated_hlc ELSE server_sessions.updated_hlc END",
                )?;
                stmt.execute(params![
                    input.org_id.as_str(),
                    project_id.as_str(),
                    &sid_str,
                    display_slug,
                    title,
                    &hlc_str,
                    origin_harness.as_str(),
                    origin_conversation_id,
                    origin_device_id,
                    visibility.as_str(),
                    i64::from(*archived),
                    created_at,
                ])?;

                // Zero-Knowledge Privacy Guard: index in FTS5 ONLY for Enterprise KMS projects!
                if project_tier == EncTier::EnterpriseKms {
                    let mut del_fts = tx.prepare_cached(
                        "DELETE FROM server_fts_sessions WHERE org_id = ?1 AND project_id = ?2 AND session_id = ?3",
                    )?;
                    del_fts.execute(params![input.org_id.as_str(), project_id.as_str(), &sid_str])?;
                    let mut ins_fts = tx.prepare_cached(
                        "INSERT INTO server_fts_sessions (org_id, project_id, session_id, title, display_slug) \
                         VALUES (?1, ?2, ?3, ?4, ?5)",
                    )?;
                    ins_fts.execute(params![
                        input.org_id.as_str(),
                        project_id.as_str(),
                        &sid_str,
                        title,
                        display_slug,
                    ])?;
                }

                (Some(*session_id), None)
            }
            HwalEventPayload::HeadAdvance {
                project_id,
                session_id,
                head_id,
                harness,
                source_conversation_id,
                snapshot_hash,
                tip_turn_hash,
                pack_hash,
                required_chunks,
                turn_blob_chunks: _,
                forked_from,
            } => {
                let sid_str = session_id.to_string();
                let chunks_json = serde_json::to_string(required_chunks)?;
                let forked_json = forked_from
                    .as_ref()
                    .map(serde_json::to_string)
                    .transpose()?;

                // Transactional upsert keyed by (org_id, project_id, session_id, head_id)
                let mut stmt = tx.prepare_cached(
                    "INSERT INTO server_session_heads \
                     (org_id, project_id, session_id, head_id, owner_device_id, owner_actor_id, harness, source_conversation_id, \
                      head_snapshot_hash, tip_turn_hash, pack_hash, required_chunks_json, forked_from_json, server_seq, updated_hlc, updated_at) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16) \
                     ON CONFLICT(org_id, project_id, session_id, head_id) DO UPDATE SET \
                       owner_device_id = excluded.owner_device_id, \
                       owner_actor_id = excluded.owner_actor_id, \
                       harness = excluded.harness, \
                       source_conversation_id = COALESCE(excluded.source_conversation_id, server_session_heads.source_conversation_id), \
                       head_snapshot_hash = CASE WHEN excluded.updated_hlc >= server_session_heads.updated_hlc THEN excluded.head_snapshot_hash ELSE server_session_heads.head_snapshot_hash END, \
                       tip_turn_hash = CASE WHEN excluded.updated_hlc >= server_session_heads.updated_hlc THEN excluded.tip_turn_hash ELSE server_session_heads.tip_turn_hash END, \
                       pack_hash = CASE WHEN excluded.updated_hlc >= server_session_heads.updated_hlc THEN excluded.pack_hash ELSE server_session_heads.pack_hash END, \
                       required_chunks_json = CASE WHEN excluded.updated_hlc >= server_session_heads.updated_hlc THEN excluded.required_chunks_json ELSE server_session_heads.required_chunks_json END, \
                       forked_from_json = COALESCE(excluded.forked_from_json, server_session_heads.forked_from_json), \
                       server_seq = excluded.server_seq, \
                       updated_hlc = CASE WHEN excluded.updated_hlc > server_session_heads.updated_hlc THEN excluded.updated_hlc ELSE server_session_heads.updated_hlc END, \
                       updated_at = excluded.updated_at",
                )?;
                stmt.execute(params![
                    input.org_id.as_str(),
                    project_id.as_str(),
                    &sid_str,
                    head_id.as_str(),
                    &input.writer_device_id,
                    &input.actor_id,
                    harness.as_str(),
                    source_conversation_id,
                    snapshot_hash.as_str(),
                    tip_turn_hash.as_ref().map(ContentHash::as_str),
                    pack_hash.as_str(),
                    &chunks_json,
                    &forked_json,
                    server_seq as i64,
                    &hlc_str,
                    &now,
                ])?;

                // Automatically record pack and chunk hashes into server_objects for instant dedup!
                objects_to_register.push((
                    ObjectKind::Pack,
                    pack_hash.clone(),
                    0,
                    None,
                    project_id.clone(),
                ));
                for ch in required_chunks {
                    objects_to_register.push((
                        ObjectKind::Chunk,
                        ch.clone(),
                        0,
                        None,
                        project_id.clone(),
                    ));
                }

                (Some(*session_id), Some(head_id.clone()))
            }
            HwalEventPayload::TagDelta {
                session_id,
                tag,
                op,
            } => {
                let sid_str = session_id.to_string();
                match op {
                    TagOp::Add => {
                        let mut stmt = tx.prepare_cached(
                            "INSERT INTO server_session_tags (org_id, project_id, session_id, tag, added_hlc, deleted_hlc) \
                             VALUES (?1, ?2, ?3, ?4, ?5, NULL) \
                             ON CONFLICT(org_id, session_id, tag) DO UPDATE SET \
                               added_hlc = CASE WHEN excluded.added_hlc > server_session_tags.added_hlc THEN excluded.added_hlc ELSE server_session_tags.added_hlc END, \
                               deleted_hlc = CASE WHEN excluded.added_hlc >= COALESCE(server_session_tags.deleted_hlc, '') THEN NULL ELSE server_session_tags.deleted_hlc END",
                        )?;
                        stmt.execute(params![
                            input.org_id.as_str(),
                            ev_project_id.as_str(),
                            &sid_str,
                            tag,
                            &hlc_str,
                        ])?;
                    }
                    TagOp::Remove => {
                        let mut stmt = tx.prepare_cached(
                            "INSERT INTO server_session_tags (org_id, project_id, session_id, tag, added_hlc, deleted_hlc) \
                             VALUES (?1, ?2, ?3, ?4, '', ?5) \
                             ON CONFLICT(org_id, session_id, tag) DO UPDATE SET \
                               deleted_hlc = CASE WHEN excluded.deleted_hlc > COALESCE(server_session_tags.deleted_hlc, '') THEN excluded.deleted_hlc ELSE server_session_tags.deleted_hlc END",
                        )?;
                        stmt.execute(params![
                            input.org_id.as_str(),
                            ev_project_id.as_str(),
                            &sid_str,
                            tag,
                            &hlc_str,
                        ])?;
                    }
                }
                (Some(*session_id), None)
            }
        };

        let event_json = serde_json::to_string(ev)?;
        let mut ins_ev = tx.prepare_cached(
            "INSERT OR IGNORE INTO server_events \
             (server_seq, event_ordinal, event_id, org_id, project_id, session_id, head_id, writer_device_id, actor_id, event_type, hlc, event_json, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        )?;
        ins_ev.execute(params![
            server_seq as i64,
            ord as i64,
            ev.event_id.to_string(),
            input.org_id.as_str(),
            ev_project_id.as_str(),
            session_id_opt.map(|s| s.to_string()),
            head_id_opt.as_ref().map(HeadId::as_str),
            &input.writer_device_id,
            &input.actor_id,
            ev.event_type(),
            &hlc_str,
            &event_json,
            &now,
        ])?;

        accepted_event_ids.push(ev.event_id);
        sse_events.push(SseChangeEvent {
            org_id: input.org_id.clone(),
            project_id: ev_project_id,
            server_seq,
            event_type: ev.event_type().to_string(),
            session_id: session_id_opt,
            head_id: head_id_opt,
            writer_device_id: input.writer_device_id.clone(),
            hlc: ev.hlc,
            created_at: now.clone(),
        });
    }

    // Validate/initialize default_project_id on object-only pushes too (prevents enc_tier downgrade).
    if input.events.is_empty() && input.searchable_turns.is_empty() {
        if let Some(ref pid) = input.default_project_id {
            if !input.write_scope.allows(pid.as_str()) {
                return Err(ServerError::Forbidden(format!(
                    "actor '{}' lacks write permission for project '{}' in org '{}'",
                    input.actor_id, pid, input.org_id
                )));
            }
            let _ = ensure_project_row_in_tx(tx, &input.org_id, pid, "", input.enc_tier, &now)?;
            touched_projects.insert(pid.to_string());
        }
    }

    // Register explicit objects alongside auto-extracted pack/chunk hashes.
    let fallback_project = input
        .default_project_id
        .clone()
        .or_else(|| {
            touched_projects
                .iter()
                .next()
                .and_then(|s| ProjectId::new(s).ok())
        })
        .unwrap_or_else(ProjectId::global);
    for obj in input.objects {
        objects_to_register.push((
            obj.kind,
            obj.hash,
            obj.size_bytes,
            obj.object_key,
            fallback_project.clone(),
        ));
    }

    let mut deduped_objects = 0usize;
    let mut seen_org_objs: HashSet<(ObjectKind, ContentHash)> = HashSet::new();
    let mut seen_proj_objs: HashSet<(ProjectId, ObjectKind, ContentHash)> = HashSet::new();
    let mut ins_obj = tx.prepare_cached(
        "INSERT OR IGNORE INTO server_objects \
         (org_id, object_kind, object_hash, object_key, size_bytes, first_project_id, uploaded_by_actor, created_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
    )?;
    let mut ins_proj_obj = tx.prepare_cached(
        "INSERT OR IGNORE INTO server_project_objects \
         (org_id, project_id, kind, hash, created_at) \
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    for (kind, hash, size_bytes, opt_key, proj_id) in objects_to_register {
        if seen_proj_objs.insert((proj_id.clone(), kind, hash.clone())) {
            ins_proj_obj.execute(params![
                input.org_id.as_str(),
                proj_id.as_str(),
                kind.as_str(),
                hash.as_str(),
                &now,
            ])?;
        }
        if !seen_org_objs.insert((kind, hash.clone())) {
            continue;
        }
        let key = opt_key.unwrap_or_else(|| {
            canonical_object_key(&input.object_key_prefix, &input.org_id, kind, &hash)
        });
        let changed = ins_obj.execute(params![
            input.org_id.as_str(),
            kind.as_str(),
            hash.as_str(),
            &key,
            size_bytes as i64,
            proj_id.as_str(),
            &input.actor_id,
            &now,
        ])?;
        if changed == 0 {
            deduped_objects += 1;
        }
    }

    // Index searchable turns ONLY for Enterprise KMS projects (strict Zero-Knowledge E2EE Guard!)
    for turn in input.searchable_turns {
        if !input.write_scope.allows(turn.project_id.as_str()) {
            return Err(ServerError::Forbidden(format!(
                "actor '{}' lacks write permission for searchable turn in project '{}' (org '{}')",
                input.actor_id, turn.project_id, input.org_id
            )));
        }
        let tier = ensure_project_row_in_tx(
            tx,
            &input.org_id,
            &turn.project_id,
            &turn.hlc.encode(),
            input.enc_tier,
            &now,
        )?;
        if tier != EncTier::EnterpriseKms {
            // Strictly drop plaintext turns for E2EE projects — zero-knowledge invariant!
            continue;
        }
        let sid_str = turn.session_id.to_string();
        let mut ins_turn = tx.prepare_cached(
            "INSERT INTO server_turns \
             (org_id, project_id, session_id, head_id, turn_hash, role, source_harness, content_text, code_commit_sha, code_branch, pr_url, created_at, hlc) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13) \
             ON CONFLICT(org_id, project_id, turn_hash) DO UPDATE SET \
               code_commit_sha = COALESCE(excluded.code_commit_sha, server_turns.code_commit_sha), \
               code_branch = COALESCE(excluded.code_branch, server_turns.code_branch), \
               pr_url = COALESCE(excluded.pr_url, server_turns.pr_url)",
        )?;
        ins_turn.execute(params![
            input.org_id.as_str(),
            turn.project_id.as_str(),
            &sid_str,
            turn.head_id.as_str(),
            turn.turn_hash.as_str(),
            turn.role.as_str(),
            turn.source_harness.as_str(),
            &turn.content_text,
            &turn.code_commit_sha,
            &turn.code_branch,
            &turn.pr_url,
            &turn.created_at,
            turn.hlc.encode(),
        ])?;

        let mut del_fts = tx.prepare_cached(
            "DELETE FROM server_fts_turns WHERE org_id = ?1 AND project_id = ?2 AND turn_hash = ?3",
        )?;
        del_fts.execute(params![
            input.org_id.as_str(),
            turn.project_id.as_str(),
            turn.turn_hash.as_str(),
        ])?;
        let mut ins_fts = tx.prepare_cached(
            "INSERT INTO server_fts_turns (org_id, project_id, session_id, turn_hash, content_text) \
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )?;
        ins_fts.execute(params![
            input.org_id.as_str(),
            turn.project_id.as_str(),
            &sid_str,
            turn.turn_hash.as_str(),
            &turn.content_text,
        ])?;
    }

    // Immutable SHA-256 hash-chained audit entry
    let audit_resource = touched_projects
        .iter()
        .next()
        .cloned()
        .unwrap_or_else(|| fallback_project.to_string());
    let audit = seq_state.append_audit_in_tx(
        tx,
        NewAuditEntry {
            org_id: input.org_id.to_string(),
            actor_id: input.actor_id,
            action: "sync.push".to_string(),
            resource_type: "project".to_string(),
            resource_id: audit_resource,
            outcome: "allow".to_string(),
            details_json: serde_json::json!({
                "serverSeq": server_seq,
                "eventCount": accepted_event_ids.len(),
                "dedupedObjects": deduped_objects,
                "writerDeviceId": input.writer_device_id,
            })
            .to_string(),
            created_at: now,
        },
    )?;

    Ok(PushCommitResult {
        ack: PushAck {
            accepted_event_ids,
            cursor_value: server_seq.to_string(),
            server_seq: Some(server_seq),
            deduped_objects,
        },
        sse_events,
        audit_seq: audit.seq,
    })
}

fn exec_ensure_active_kek(
    tx: &Transaction<'_>,
    org_id: &OrgId,
    kek_ref: &str,
    kek_material_b64: &str,
) -> ServerResult<KmsKekRecord> {
    let now = now_iso8601_utc();
    let mut ins = tx.prepare_cached(
        "INSERT OR IGNORE INTO server_kms_keks (org_id, kek_ref, kek_material_b64, status, created_at, revoked_at) \
         VALUES (?1, ?2, ?3, 'active', ?4, NULL)",
    )?;
    ins.execute(params![org_id.as_str(), kek_ref, kek_material_b64, &now])?;

    let mut sel = tx.prepare_cached(
        "SELECT org_id, kek_ref, kek_material_b64, status, created_at, revoked_at \
         FROM server_kms_keks WHERE org_id = ?1 AND kek_ref = ?2",
    )?;
    let rec = sel.query_row(params![org_id.as_str(), kek_ref], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, Option<String>>(5)?,
        ))
    })?;
    Ok(KmsKekRecord {
        org_id: OrgId::new(rec.0)?,
        kek_ref: rec.1,
        kek_material_b64: rec.2,
        status: KmsKekStatus::from_str(&rec.3)?,
        created_at: rec.4,
        revoked_at: rec.5,
    })
}

fn exec_shred_kek(tx: &Transaction<'_>, org_id: &OrgId, kek_ref: &str) -> ServerResult<bool> {
    let now = now_iso8601_utc();
    let mut upd_kek = tx.prepare_cached(
        "UPDATE server_kms_keks SET status = 'shredded', kek_material_b64 = ?1, revoked_at = ?2 \
         WHERE org_id = ?3 AND kek_ref = ?4",
    )?;
    let changed = upd_kek.execute(params![
        CRYPTO_SHREDDED_MARKER,
        &now,
        org_id.as_str(),
        kek_ref
    ])?;
    if changed == 0 {
        return Ok(false);
    }

    // Mark all DEKs wrapped under this shredded KEK as revoked & wipe wrapped material.
    let mut upd_deks = tx.prepare_cached(
        "UPDATE server_vault_keys SET status = 'revoked', wrapped_dek_b64 = ?1, revoked_at = ?2 \
         WHERE org_id = ?3 AND kek_ref = ?4",
    )?;
    upd_deks.execute(params![
        CRYPTO_SHREDDED_MARKER,
        &now,
        org_id.as_str(),
        kek_ref
    ])?;
    Ok(true)
}

fn exec_insert_rotated_vault_key(
    tx: &Transaction<'_>,
    org_id: &OrgId,
    meta: &VaultKeyMeta,
) -> ServerResult<Option<String>> {
    let scope_type = meta.scope.scope_type();
    let scope_id = meta.scope.scope_id();

    let mut find_prev = tx.prepare_cached(
        "SELECT key_id FROM server_vault_keys \
         WHERE org_id = ?1 AND scope_type = ?2 AND scope_id = ?3 AND status = 'active' LIMIT 1",
    )?;
    let prev_key_id: Option<String> = find_prev
        .query_row(params![org_id.as_str(), scope_type, &scope_id], |r| {
            r.get(0)
        })
        .optional()?;

    let mut mark_rot = tx.prepare_cached(
        "UPDATE server_vault_keys SET status = 'rotated' \
         WHERE org_id = ?1 AND scope_type = ?2 AND scope_id = ?3 AND status = 'active'",
    )?;
    mark_rot.execute(params![org_id.as_str(), scope_type, &scope_id])?;

    let mut ins = tx.prepare_cached(
        "INSERT INTO server_vault_keys \
         (org_id, key_id, scope_type, scope_id, enc_tier, wrapped_dek_b64, kek_ref, status, created_at, revoked_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, NULL)",
    )?;
    ins.execute(params![
        org_id.as_str(),
        &meta.key_id,
        scope_type,
        &scope_id,
        meta.enc_tier.as_str(),
        &meta.wrapped_dek_b64,
        &meta.kek_ref,
        meta.status.as_str(),
        &meta.created_at,
    ])?;

    Ok(prev_key_id)
}

fn exec_revoke_vault_key(tx: &Transaction<'_>, org_id: &OrgId, key_id: &str) -> ServerResult<bool> {
    let now = now_iso8601_utc();
    let mut upd = tx.prepare_cached(
        "UPDATE server_vault_keys SET status = 'revoked', wrapped_dek_b64 = ?1, revoked_at = ?2 \
         WHERE org_id = ?3 AND key_id = ?4",
    )?;
    let changed = upd.execute(params![
        CRYPTO_SHREDDED_MARKER,
        &now,
        org_id.as_str(),
        key_id
    ])?;
    Ok(changed > 0)
}

fn exec_revoke_kms_principal(
    tx: &Transaction<'_>,
    org_id: &OrgId,
    actor_id: &str,
    kek_ref: &str,
    revoked_by: &str,
    reason: Option<&str>,
) -> ServerResult<()> {
    let now = now_iso8601_utc();
    let mut stmt = tx.prepare_cached(
        "INSERT INTO server_kms_principal_revocations (org_id, actor_id, kek_ref, revoked_by, reason, revoked_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
         ON CONFLICT(org_id, actor_id, kek_ref) DO UPDATE SET \
           revoked_by = excluded.revoked_by, \
           reason = excluded.reason, \
           revoked_at = excluded.revoked_at",
    )?;
    stmt.execute(params![
        org_id.as_str(),
        actor_id,
        kek_ref,
        revoked_by,
        reason,
        &now,
    ])?;
    Ok(())
}

fn exec_put_or_get_e2ee_vault_key(
    tx: &Transaction<'_>,
    org_id: &OrgId,
    scope_key: &str,
    meta: &VaultKeyMeta,
    actor_id: &str,
) -> ServerResult<(VaultKeyMeta, bool)> {
    let now = now_iso8601_utc();
    let json = serde_json::to_string(meta)?;
    let mut ins = tx.prepare_cached(
        "INSERT OR IGNORE INTO server_e2ee_vault_keys \
         (org_id, scope_key, vault_key_json, created_by, created_at) \
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    let inserted = ins.execute(params![
        org_id.as_str(),
        scope_key,
        &json,
        actor_id,
        &now,
    ])?;

    let mut sel = tx.prepare_cached(
        "SELECT vault_key_json FROM server_e2ee_vault_keys \
         WHERE org_id = ?1 AND scope_key = ?2",
    )?;
    let stored_json: String = sel.query_row(params![org_id.as_str(), scope_key], |r| r.get(0))?;
    let canonical: VaultKeyMeta = serde_json::from_str(&stored_json)?;
    Ok((canonical, inserted > 0))
}

// ---------------------------------------------------------------------------
// Read Implementations (Safe on Read-Only WAL Pool Connections)
// ---------------------------------------------------------------------------

fn query_health_check(conn: &Connection) -> ServerResult<()> {
    let one: i64 = conn.query_row("SELECT 1", [], |r| r.get(0))?;
    if one != 1 {
        return Err(ServerError::Database("SQLite health probe failed".into()));
    }
    Ok(())
}

fn query_authenticate_token_hash(
    conn: &Connection,
    token_hash: &str,
) -> ServerResult<Option<Principal>> {
    let mut stmt = conn.prepare_cached(
        "SELECT actor_id, org_id, roles_json, revoked FROM server_tokens WHERE token_hash = ?1",
    )?;
    let row: Option<(String, String, String, i64)> = stmt
        .query_row(params![token_hash], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .optional()?;
    let Some((actor_id, org_id_raw, roles_json, revoked)) = row else {
        return Ok(None);
    };
    if revoked != 0 {
        return Ok(None);
    }

    let org_id = OrgId::new(org_id_raw)?;
    let roles: Vec<Role> = serde_json::from_str(&roles_json)?;

    let mut grants_stmt = conn.prepare_cached(
        "SELECT project_id, role FROM server_rbac_grants \
         WHERE org_id = ?1 AND actor_id = ?2 AND revoked = 0",
    )?;
    let mut project_grants: BTreeMap<String, Vec<Role>> = BTreeMap::new();
    let mut rows = grants_stmt.query(params![org_id.as_str(), &actor_id])?;
    while let Some(r) = rows.next()? {
        let pid: String = r.get(0)?;
        let role_str: String = r.get(1)?;
        let role = Role::from_str(&role_str)?;
        project_grants.entry(pid).or_default().push(role);
    }

    Ok(Some(Principal {
        actor_id,
        org_id,
        roles,
        project_grants,
    }))
}

fn query_get_project_enc_tier(
    conn: &Connection,
    org_id: &OrgId,
    project_id: &ProjectId,
) -> ServerResult<Option<EncTier>> {
    let mut stmt = conn.prepare_cached(
        "SELECT enc_tier FROM server_projects WHERE org_id = ?1 AND project_id = ?2",
    )?;
    let raw: Option<String> = stmt
        .query_row(params![org_id.as_str(), project_id.as_str()], |r| r.get(0))
        .optional()?;
    match raw {
        Some(s) => Ok(Some(EncTier::from_str(&s)?)),
        None => Ok(None),
    }
}

fn query_check_objects_present(
    conn: &Connection,
    org_id: &OrgId,
    project_id: Option<&ProjectId>,
    items: &[(ObjectKind, ContentHash)],
) -> ServerResult<HashSet<(ObjectKind, ContentHash)>> {
    let mut present = HashSet::new();
    if let Some(pid) = project_id {
        let mut stmt = conn.prepare_cached(
            "SELECT 1 FROM server_project_objects \
             WHERE org_id = ?1 AND project_id = ?2 AND kind = ?3 AND hash = ?4 LIMIT 1",
        )?;
        for (kind, hash) in items {
            let found: Option<i64> = stmt
                .query_row(
                    params![org_id.as_str(), pid.as_str(), kind.as_str(), hash.as_str()],
                    |r| r.get(0),
                )
                .optional()?;
            if found.is_some() {
                present.insert((*kind, hash.clone()));
            }
        }
    } else {
        let mut stmt = conn.prepare_cached(
            "SELECT 1 FROM server_project_objects \
             WHERE org_id = ?1 AND kind = ?2 AND hash = ?3 LIMIT 1",
        )?;
        for (kind, hash) in items {
            let found: Option<i64> = stmt
                .query_row(params![org_id.as_str(), kind.as_str(), hash.as_str()], |r| {
                    r.get(0)
                })
                .optional()?;
            if found.is_some() {
                present.insert((*kind, hash.clone()));
            }
        }
    }
    Ok(present)
}

fn query_get_e2ee_vault_key(
    conn: &Connection,
    org_id: &OrgId,
    scope_key: &str,
) -> ServerResult<Option<VaultKeyMeta>> {
    let mut stmt = conn.prepare_cached(
        "SELECT vault_key_json FROM server_e2ee_vault_keys \
         WHERE org_id = ?1 AND scope_key = ?2",
    )?;
    let raw: Option<String> = stmt
        .query_row(params![org_id.as_str(), scope_key], |r| r.get(0))
        .optional()?;
    match raw {
        Some(json) => Ok(Some(serde_json::from_str(&json)?)),
        None => Ok(None),
    }
}

fn build_in_placeholders(start_idx: usize, count: usize) -> String {
    (start_idx..start_idx + count)
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn query_pull_events(conn: &Connection, query: &PullQuery) -> ServerResult<PullBatch> {
    let limit = query.limit.clamp(1, 5000);
    let mut updated_cursors = SyncCursorSet::default();

    let allowed_set: Option<HashSet<&str>> = match &query.project_scope {
        ProjectScope::AllInOrg => None,
        ProjectScope::Specific(list) => {
            if list.is_empty() {
                return Ok(PullBatch {
                    events: Vec::new(),
                    updated_cursors,
                    has_more: false,
                });
            }
            Some(list.iter().map(String::as_str).collect())
        }
    };

    if let Some(ref pid) = query.project_id {
        if let Some(ref set) = allowed_set {
            if !set.contains(pid.as_str()) {
                return Ok(PullBatch {
                    events: Vec::new(),
                    updated_cursors,
                    has_more: false,
                });
            }
        }
    }

    let mut raw_rows: Vec<(u64, String, String)> = Vec::new();
    if let Some(ref pid) = query.project_id {
        let mut stmt = conn.prepare_cached(
            "SELECT server_seq, project_id, event_json FROM server_events \
             WHERE org_id = ?1 AND project_id = ?2 AND server_seq > ?3 \
             ORDER BY server_seq ASC, event_ordinal ASC LIMIT ?4",
        )?;
        // Fetch limit + 64 so we never split a multi-event commit and can check has_more accurately.
        let mut rows = stmt.query(params![
            query.org_id.as_str(),
            pid.as_str(),
            query.after_seq as i64,
            (limit + 64) as i64,
        ])?;
        while let Some(r) = rows.next()? {
            let seq: i64 = r.get(0)?;
            raw_rows.push((seq.max(0) as u64, r.get(1)?, r.get(2)?));
        }
    } else {
        let mut stmt = conn.prepare_cached(
            "SELECT server_seq, project_id, event_json FROM server_events \
             WHERE org_id = ?1 AND server_seq > ?2 \
             ORDER BY server_seq ASC, event_ordinal ASC",
        )?;
        let mut rows = stmt.query(params![query.org_id.as_str(), query.after_seq as i64])?;
        while let Some(r) = rows.next()? {
            let seq: i64 = r.get(0)?;
            let pid: String = r.get(1)?;
            if let Some(ref set) = allowed_set {
                if !set.contains(pid.as_str()) {
                    continue;
                }
            }
            raw_rows.push((seq.max(0) as u64, pid, r.get(2)?));
            if raw_rows.len() >= limit + 64 {
                break;
            }
        }
    }

    let mut events = Vec::new();
    let mut has_more = false;
    let mut last_seq_emitted: Option<u64> = None;

    for (idx, (seq, pid, event_json)) in raw_rows.iter().enumerate() {
        if events.len() >= limit && last_seq_emitted != Some(*seq) {
            has_more = idx < raw_rows.len();
            break;
        }
        let ev: HwalEvent = serde_json::from_str(event_json)?;
        events.push(ev);
        last_seq_emitted = Some(*seq);
        updated_cursors
            .server_project_cursors
            .insert(pid.clone(), seq.to_string());
    }

    if let Some(ref pid) = query.project_id {
        updated_cursors
            .server_project_cursors
            .entry(pid.to_string())
            .or_insert_with(|| query.after_seq.to_string());
    }

    Ok(PullBatch {
        events,
        updated_cursors,
        has_more,
    })
}

fn escape_like(input: &str) -> String {
    input
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

fn query_search(conn: &Connection, query: &SearchQuery) -> ServerResult<SearchResponse> {
    let trimmed = query.query.trim();
    if trimmed.is_empty() {
        return Ok(SearchResponse {
            query: String::new(),
            sessions: Vec::new(),
            turns: Vec::new(),
            used_fts: false,
        });
    }

    let limit = query.limit.clamp(1, 200);
    let scoped_projects: Option<&[String]> = match (&query.project_id, &query.project_scope) {
        (Some(pid), scope) => {
            if !scope.allows(pid.as_str()) {
                return Ok(SearchResponse {
                    query: trimmed.to_string(),
                    sessions: Vec::new(),
                    turns: Vec::new(),
                    used_fts: false,
                });
            }
            None
        }
        (None, ProjectScope::AllInOrg) => None,
        (None, ProjectScope::Specific(list)) => {
            if list.is_empty() {
                return Ok(SearchResponse {
                    query: trimmed.to_string(),
                    sessions: Vec::new(),
                    turns: Vec::new(),
                    used_fts: false,
                });
            }
            Some(list.as_slice())
        }
    };

    let use_fts = trimmed.chars().count() >= 3;
    let mut sessions = Vec::new();
    let mut turns = Vec::new();

    if use_fts {
        let fts_query = format!("\"{}\"", trimmed.replace('"', "\"\""));

        // 1. Search sessions strictly scoped to org + Enterprise KMS + SQL-level RBAC BEFORE LIMIT!
        if let Some(allowed) = scoped_projects {
            let placeholders = build_in_placeholders(3, allowed.len());
            let limit_idx = 3 + allowed.len();
            let sql = format!(
                "SELECT s.project_id, s.session_id, s.title, s.display_slug, s.origin_harness, s.updated_hlc, bm25(server_fts_sessions) AS rank \
                 FROM server_fts_sessions \
                 JOIN server_sessions s ON s.org_id = server_fts_sessions.org_id \
                   AND s.project_id = server_fts_sessions.project_id \
                   AND s.session_id = server_fts_sessions.session_id \
                 JOIN server_projects p ON p.org_id = s.org_id AND p.project_id = s.project_id \
                 WHERE server_fts_sessions MATCH ?1 \
                   AND server_fts_sessions.org_id = ?2 \
                   AND p.enc_tier = 'enterprise_kms' \
                   AND s.project_id IN ({placeholders}) \
                 ORDER BY rank ASC LIMIT ?{limit_idx}"
            );
            let mut bind_vals: Vec<SqlValue> = Vec::with_capacity(3 + allowed.len());
            bind_vals.push(SqlValue::Text(fts_query.clone()));
            bind_vals.push(SqlValue::Text(query.org_id.to_string()));
            for pid in allowed {
                bind_vals.push(SqlValue::Text(pid.clone()));
            }
            bind_vals.push(SqlValue::Integer(limit as i64));
            let mut s_stmt = conn.prepare(&sql)?;
            let mut s_rows = s_stmt.query(params_from_iter(bind_vals))?;
            while let Some(r) = s_rows.next()? {
                let pid_str: String = r.get(0)?;
                let sid_str: String = r.get(1)?;
                let rank: f64 = r.get(6)?;
                sessions.push(ServerSessionSearchHit {
                    project_id: ProjectId::new(pid_str)?,
                    session_id: SessionId::from_str(&sid_str)?,
                    title: r.get(2)?,
                    display_slug: r.get(3)?,
                    origin_harness: r.get(4)?,
                    updated_hlc: r.get(5)?,
                    score: -rank,
                });
            }
        } else {
            let mut s_stmt = conn.prepare_cached(
                "SELECT s.project_id, s.session_id, s.title, s.display_slug, s.origin_harness, s.updated_hlc, bm25(server_fts_sessions) AS rank \
                 FROM server_fts_sessions \
                 JOIN server_sessions s ON s.org_id = server_fts_sessions.org_id \
                   AND s.project_id = server_fts_sessions.project_id \
                   AND s.session_id = server_fts_sessions.session_id \
                 JOIN server_projects p ON p.org_id = s.org_id AND p.project_id = s.project_id \
                 WHERE server_fts_sessions MATCH ?1 \
                   AND server_fts_sessions.org_id = ?2 \
                   AND p.enc_tier = 'enterprise_kms' \
                   AND (?3 IS NULL OR s.project_id = ?3) \
                 ORDER BY rank ASC LIMIT ?4",
            )?;
            let mut s_rows = s_stmt.query(params![
                &fts_query,
                query.org_id.as_str(),
                query.project_id.as_ref().map(ProjectId::as_str),
                limit as i64,
            ])?;
            while let Some(r) = s_rows.next()? {
                let pid_str: String = r.get(0)?;
                let sid_str: String = r.get(1)?;
                let rank: f64 = r.get(6)?;
                sessions.push(ServerSessionSearchHit {
                    project_id: ProjectId::new(pid_str)?,
                    session_id: SessionId::from_str(&sid_str)?,
                    title: r.get(2)?,
                    display_slug: r.get(3)?,
                    origin_harness: r.get(4)?,
                    updated_hlc: r.get(5)?,
                    score: -rank,
                });
            }
        }

        // 2. Search turns strictly scoped to org + Enterprise KMS + SQL-level RBAC BEFORE LIMIT!
        if let Some(allowed) = scoped_projects {
            let placeholders = build_in_placeholders(3, allowed.len());
            let limit_idx = 3 + allowed.len();
            let sql = format!(
                "SELECT t.project_id, t.session_id, t.head_id, t.turn_hash, t.role, t.source_harness, t.content_text, \
                        t.code_commit_sha, t.code_branch, t.pr_url, t.created_at, bm25(server_fts_turns) AS rank \
                 FROM server_fts_turns \
                 JOIN server_turns t ON t.org_id = server_fts_turns.org_id \
                   AND t.project_id = server_fts_turns.project_id \
                   AND t.turn_hash = server_fts_turns.turn_hash \
                 JOIN server_projects p ON p.org_id = t.org_id AND p.project_id = t.project_id \
                 WHERE server_fts_turns MATCH ?1 \
                   AND server_fts_turns.org_id = ?2 \
                   AND p.enc_tier = 'enterprise_kms' \
                   AND t.project_id IN ({placeholders}) \
                 ORDER BY rank ASC LIMIT ?{limit_idx}"
            );
            let mut bind_vals: Vec<SqlValue> = Vec::with_capacity(3 + allowed.len());
            bind_vals.push(SqlValue::Text(fts_query));
            bind_vals.push(SqlValue::Text(query.org_id.to_string()));
            for pid in allowed {
                bind_vals.push(SqlValue::Text(pid.clone()));
            }
            bind_vals.push(SqlValue::Integer(limit as i64));
            let mut t_stmt = conn.prepare(&sql)?;
            let mut t_rows = t_stmt.query(params_from_iter(bind_vals))?;
            while let Some(r) = t_rows.next()? {
                let pid_str: String = r.get(0)?;
                let sid_str: String = r.get(1)?;
                let hid_str: String = r.get(2)?;
                let th_str: String = r.get(3)?;
                let full_text: String = r.get(6)?;
                let rank: f64 = r.get(11)?;
                turns.push(ServerTurnSearchHit {
                    project_id: ProjectId::new(pid_str)?,
                    session_id: SessionId::from_str(&sid_str)?,
                    head_id: HeadId::parse(hid_str)?,
                    turn_hash: ContentHash::parse(th_str)?,
                    role: r.get(4)?,
                    source_harness: r.get(5)?,
                    content_preview: full_text.chars().take(240).collect(),
                    code_commit_sha: r.get(7)?,
                    code_branch: r.get(8)?,
                    pr_url: r.get(9)?,
                    created_at: r.get(10)?,
                    score: -rank,
                });
            }
        } else {
            let mut t_stmt = conn.prepare_cached(
                "SELECT t.project_id, t.session_id, t.head_id, t.turn_hash, t.role, t.source_harness, t.content_text, \
                        t.code_commit_sha, t.code_branch, t.pr_url, t.created_at, bm25(server_fts_turns) AS rank \
                 FROM server_fts_turns \
                 JOIN server_turns t ON t.org_id = server_fts_turns.org_id \
                   AND t.project_id = server_fts_turns.project_id \
                   AND t.turn_hash = server_fts_turns.turn_hash \
                 JOIN server_projects p ON p.org_id = t.org_id AND p.project_id = t.project_id \
                 WHERE server_fts_turns MATCH ?1 \
                   AND server_fts_turns.org_id = ?2 \
                   AND p.enc_tier = 'enterprise_kms' \
                   AND (?3 IS NULL OR t.project_id = ?3) \
                 ORDER BY rank ASC LIMIT ?4",
            )?;
            let mut t_rows = t_stmt.query(params![
                &fts_query,
                query.org_id.as_str(),
                query.project_id.as_ref().map(ProjectId::as_str),
                limit as i64,
            ])?;
            while let Some(r) = t_rows.next()? {
                let pid_str: String = r.get(0)?;
                let sid_str: String = r.get(1)?;
                let hid_str: String = r.get(2)?;
                let th_str: String = r.get(3)?;
                let full_text: String = r.get(6)?;
                let rank: f64 = r.get(11)?;
                turns.push(ServerTurnSearchHit {
                    project_id: ProjectId::new(pid_str)?,
                    session_id: SessionId::from_str(&sid_str)?,
                    head_id: HeadId::parse(hid_str)?,
                    turn_hash: ContentHash::parse(th_str)?,
                    role: r.get(4)?,
                    source_harness: r.get(5)?,
                    content_preview: full_text.chars().take(240).collect(),
                    code_commit_sha: r.get(7)?,
                    code_branch: r.get(8)?,
                    pr_url: r.get(9)?,
                    created_at: r.get(10)?,
                    score: -rank,
                });
            }
        }
    } else {
        let pattern = format!("%{}%", escape_like(trimmed));

        if let Some(allowed) = scoped_projects {
            let placeholders = build_in_placeholders(3, allowed.len());
            let limit_idx = 3 + allowed.len();
            let sql_s = format!(
                "SELECT s.project_id, s.session_id, s.title, s.display_slug, s.origin_harness, s.updated_hlc \
                 FROM server_sessions s \
                 JOIN server_projects p ON p.org_id = s.org_id AND p.project_id = s.project_id \
                 WHERE s.org_id = ?1 \
                   AND p.enc_tier = 'enterprise_kms' \
                   AND (s.title LIKE ?2 ESCAPE '\\' OR s.display_slug LIKE ?2 ESCAPE '\\') \
                   AND s.project_id IN ({placeholders}) \
                 ORDER BY s.updated_hlc DESC LIMIT ?{limit_idx}"
            );
            let mut bind_s: Vec<SqlValue> = Vec::with_capacity(3 + allowed.len());
            bind_s.push(SqlValue::Text(query.org_id.to_string()));
            bind_s.push(SqlValue::Text(pattern.clone()));
            for pid in allowed {
                bind_s.push(SqlValue::Text(pid.clone()));
            }
            bind_s.push(SqlValue::Integer(limit as i64));
            let mut s_stmt = conn.prepare(&sql_s)?;
            let mut s_rows = s_stmt.query(params_from_iter(bind_s))?;
            while let Some(r) = s_rows.next()? {
                let pid_str: String = r.get(0)?;
                let sid_str: String = r.get(1)?;
                sessions.push(ServerSessionSearchHit {
                    project_id: ProjectId::new(pid_str)?,
                    session_id: SessionId::from_str(&sid_str)?,
                    title: r.get(2)?,
                    display_slug: r.get(3)?,
                    origin_harness: r.get(4)?,
                    updated_hlc: r.get(5)?,
                    score: 1.0,
                });
            }

            let sql_t = format!(
                "SELECT t.project_id, t.session_id, t.head_id, t.turn_hash, t.role, t.source_harness, t.content_text, \
                        t.code_commit_sha, t.code_branch, t.pr_url, t.created_at \
                 FROM server_turns t \
                 JOIN server_projects p ON p.org_id = t.org_id AND p.project_id = t.project_id \
                 WHERE t.org_id = ?1 \
                   AND p.enc_tier = 'enterprise_kms' \
                   AND t.content_text LIKE ?2 ESCAPE '\\' \
                   AND t.project_id IN ({placeholders}) \
                 ORDER BY t.hlc DESC LIMIT ?{limit_idx}"
            );
            let mut bind_t: Vec<SqlValue> = Vec::with_capacity(3 + allowed.len());
            bind_t.push(SqlValue::Text(query.org_id.to_string()));
            bind_t.push(SqlValue::Text(pattern));
            for pid in allowed {
                bind_t.push(SqlValue::Text(pid.clone()));
            }
            bind_t.push(SqlValue::Integer(limit as i64));
            let mut t_stmt = conn.prepare(&sql_t)?;
            let mut t_rows = t_stmt.query(params_from_iter(bind_t))?;
            while let Some(r) = t_rows.next()? {
                let pid_str: String = r.get(0)?;
                let sid_str: String = r.get(1)?;
                let hid_str: String = r.get(2)?;
                let th_str: String = r.get(3)?;
                let full_text: String = r.get(6)?;
                turns.push(ServerTurnSearchHit {
                    project_id: ProjectId::new(pid_str)?,
                    session_id: SessionId::from_str(&sid_str)?,
                    head_id: HeadId::parse(hid_str)?,
                    turn_hash: ContentHash::parse(th_str)?,
                    role: r.get(4)?,
                    source_harness: r.get(5)?,
                    content_preview: full_text.chars().take(240).collect(),
                    code_commit_sha: r.get(7)?,
                    code_branch: r.get(8)?,
                    pr_url: r.get(9)?,
                    created_at: r.get(10)?,
                    score: 1.0,
                });
            }
        } else {
            let mut s_stmt = conn.prepare_cached(
                "SELECT s.project_id, s.session_id, s.title, s.display_slug, s.origin_harness, s.updated_hlc \
                 FROM server_sessions s \
                 JOIN server_projects p ON p.org_id = s.org_id AND p.project_id = s.project_id \
                 WHERE s.org_id = ?1 \
                   AND p.enc_tier = 'enterprise_kms' \
                   AND (?2 IS NULL OR s.project_id = ?2) \
                   AND (s.title LIKE ?3 ESCAPE '\\' OR s.display_slug LIKE ?3 ESCAPE '\\') \
                 ORDER BY s.updated_hlc DESC LIMIT ?4",
            )?;
            let mut s_rows = s_stmt.query(params![
                query.org_id.as_str(),
                query.project_id.as_ref().map(ProjectId::as_str),
                &pattern,
                limit as i64,
            ])?;
            while let Some(r) = s_rows.next()? {
                let pid_str: String = r.get(0)?;
                let sid_str: String = r.get(1)?;
                sessions.push(ServerSessionSearchHit {
                    project_id: ProjectId::new(pid_str)?,
                    session_id: SessionId::from_str(&sid_str)?,
                    title: r.get(2)?,
                    display_slug: r.get(3)?,
                    origin_harness: r.get(4)?,
                    updated_hlc: r.get(5)?,
                    score: 1.0,
                });
            }

            let mut t_stmt = conn.prepare_cached(
                "SELECT t.project_id, t.session_id, t.head_id, t.turn_hash, t.role, t.source_harness, t.content_text, \
                        t.code_commit_sha, t.code_branch, t.pr_url, t.created_at \
                 FROM server_turns t \
                 JOIN server_projects p ON p.org_id = t.org_id AND p.project_id = t.project_id \
                 WHERE t.org_id = ?1 \
                   AND p.enc_tier = 'enterprise_kms' \
                   AND (?2 IS NULL OR t.project_id = ?2) \
                   AND t.content_text LIKE ?3 ESCAPE '\\' \
                 ORDER BY t.hlc DESC LIMIT ?4",
            )?;
            let mut t_rows = t_stmt.query(params![
                query.org_id.as_str(),
                query.project_id.as_ref().map(ProjectId::as_str),
                &pattern,
                limit as i64,
            ])?;
            while let Some(r) = t_rows.next()? {
                let pid_str: String = r.get(0)?;
                let sid_str: String = r.get(1)?;
                let hid_str: String = r.get(2)?;
                let th_str: String = r.get(3)?;
                let full_text: String = r.get(6)?;
                turns.push(ServerTurnSearchHit {
                    project_id: ProjectId::new(pid_str)?,
                    session_id: SessionId::from_str(&sid_str)?,
                    head_id: HeadId::parse(hid_str)?,
                    turn_hash: ContentHash::parse(th_str)?,
                    role: r.get(4)?,
                    source_harness: r.get(5)?,
                    content_preview: full_text.chars().take(240).collect(),
                    code_commit_sha: r.get(7)?,
                    code_branch: r.get(8)?,
                    pr_url: r.get(9)?,
                    created_at: r.get(10)?,
                    score: 1.0,
                });
            }
        }
    }

    Ok(SearchResponse {
        query: trimmed.to_string(),
        sessions,
        turns,
        used_fts: use_fts,
    })
}

fn query_get_kek(
    conn: &Connection,
    org_id: &OrgId,
    kek_ref: &str,
) -> ServerResult<Option<KmsKekRecord>> {
    let mut stmt = conn.prepare_cached(
        "SELECT org_id, kek_ref, kek_material_b64, status, created_at, revoked_at \
         FROM server_kms_keks WHERE org_id = ?1 AND kek_ref = ?2",
    )?;
    let row = stmt
        .query_row(params![org_id.as_str(), kek_ref], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Option<String>>(5)?,
            ))
        })
        .optional()?;

    match row {
        Some((oid, kr, mat, st, ca, ra)) => Ok(Some(KmsKekRecord {
            org_id: OrgId::new(oid)?,
            kek_ref: kr,
            kek_material_b64: mat,
            status: KmsKekStatus::from_str(&st)?,
            created_at: ca,
            revoked_at: ra,
        })),
        None => Ok(None),
    }
}

fn parse_vault_key_row(r: &rusqlite::Row<'_>) -> ServerResult<VaultKeyMeta> {
    let key_id: String = r.get(0)?;
    let scope_type: String = r.get(1)?;
    let scope_id: String = r.get(2)?;
    let enc_tier: String = r.get(3)?;
    let wrapped_dek_b64: String = r.get(4)?;
    let kek_ref: String = r.get(5)?;
    let status: String = r.get(6)?;
    let created_at: String = r.get(7)?;

    let scope = match scope_type.as_str() {
        "vault" => KeyScope::Vault(scope_id),
        "project" => KeyScope::Project(ProjectId::new(scope_id)?),
        "session" => KeyScope::Session(SessionId::from_str(&scope_id)?),
        other => {
            return Err(ServerError::Database(format!(
                "unknown vault_key scope_type '{other}'"
            )))
        }
    };
    Ok(VaultKeyMeta {
        key_id,
        scope,
        enc_tier: EncTier::from_str(&enc_tier)?,
        wrapped_dek_b64,
        kek_ref,
        status: VaultKeyStatus::from_str(&status)?,
        created_at,
    })
}

fn query_list_vault_keys_for_scope(
    conn: &Connection,
    org_id: &OrgId,
    scope_type: &str,
    scope_id: &str,
) -> ServerResult<Vec<VaultKeyMeta>> {
    let mut stmt = conn.prepare_cached(
        "SELECT key_id, scope_type, scope_id, enc_tier, wrapped_dek_b64, kek_ref, status, created_at \
         FROM server_vault_keys \
         WHERE org_id = ?1 AND scope_type = ?2 AND scope_id = ?3 \
         ORDER BY created_at ASC, key_id ASC",
    )?;
    let mut rows = stmt.query(params![org_id.as_str(), scope_type, scope_id])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        out.push(parse_vault_key_row(r)?);
    }
    Ok(out)
}

fn query_get_vault_key(
    conn: &Connection,
    org_id: &OrgId,
    key_id: &str,
) -> ServerResult<Option<VaultKeyMeta>> {
    let mut stmt = conn.prepare_cached(
        "SELECT key_id, scope_type, scope_id, enc_tier, wrapped_dek_b64, kek_ref, status, created_at \
         FROM server_vault_keys WHERE org_id = ?1 AND key_id = ?2",
    )?;
    let mut rows = stmt.query(params![org_id.as_str(), key_id])?;
    match rows.next()? {
        Some(r) => Ok(Some(parse_vault_key_row(r)?)),
        None => Ok(None),
    }
}

fn query_is_kms_principal_revoked(
    conn: &Connection,
    org_id: &OrgId,
    actor_id: &str,
    kek_ref: &str,
) -> ServerResult<bool> {
    let mut stmt = conn.prepare_cached(
        "SELECT 1 FROM server_kms_principal_revocations \
         WHERE org_id = ?1 AND actor_id = ?2 AND (kek_ref = '*' OR kek_ref = ?3) LIMIT 1",
    )?;
    let found: Option<i64> = stmt
        .query_row(params![org_id.as_str(), actor_id, kek_ref], |r| r.get(0))
        .optional()?;
    Ok(found.is_some())
}

fn query_list_audit(
    conn: &Connection,
    org_id: &OrgId,
    after_seq: u64,
    limit: usize,
) -> ServerResult<Vec<AuditLogEntry>> {
    let lim = limit.clamp(1, 5000);
    let mut stmt = conn.prepare_cached(
        "SELECT seq, org_id, actor_id, action, resource_type, resource_id, outcome, details_json, created_at, prev_hash, entry_hash \
         FROM server_audit_log \
         WHERE org_id = ?1 AND seq > ?2 \
         ORDER BY seq ASC LIMIT ?3",
    )?;
    let mut rows = stmt.query(params![org_id.as_str(), after_seq as i64, lim as i64])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        let seq: i64 = r.get(0)?;
        out.push(AuditLogEntry {
            seq: seq.max(0) as u64,
            org_id: r.get(1)?,
            actor_id: r.get(2)?,
            action: r.get(3)?,
            resource_type: r.get(4)?,
            resource_id: r.get(5)?,
            outcome: r.get(6)?,
            details_json: r.get(7)?,
            created_at: r.get(8)?,
            prev_hash: r.get(9)?,
            entry_hash: r.get(10)?,
        });
    }
    Ok(out)
}

fn query_export_trajectories(
    conn: &Connection,
    query: &TrajectoryExportQuery,
) -> ServerResult<Vec<TrajectoryRecord>> {
    let limit = query.limit.clamp(1, 2000);
    let scoped_projects: Option<&[String]> = match (&query.project_id, &query.project_scope) {
        (Some(pid), scope) => {
            if !scope.allows(pid.as_str()) {
                return Ok(Vec::new());
            }
            None
        }
        (None, ProjectScope::AllInOrg) => None,
        (None, ProjectScope::Specific(list)) => {
            if list.is_empty() {
                return Ok(Vec::new());
            }
            Some(list.as_slice())
        }
    };

    #[allow(clippy::type_complexity)]
    let mut head_rows: Vec<(
        String,
        String,
        String,
        String,
        String,
        String,
        String,
        Option<String>,
        String,
        i64,
        String,
        String,
    )> = Vec::new();

    if let Some(allowed) = scoped_projects {
        let placeholders = build_in_placeholders(2, allowed.len());
        let limit_idx = 2 + allowed.len();
        let sql = format!(
            "SELECT h.project_id, h.session_id, h.head_id, COALESCE(s.title, h.session_id), h.harness, \
                    h.owner_device_id, h.head_snapshot_hash, h.tip_turn_hash, h.pack_hash, h.server_seq, h.updated_at, \
                    p.enc_tier \
             FROM server_session_heads h \
             JOIN server_projects p ON p.org_id = h.org_id AND p.project_id = h.project_id \
             LEFT JOIN server_sessions s ON s.org_id = h.org_id AND s.project_id = h.project_id AND s.session_id = h.session_id \
             WHERE h.org_id = ?1 \
               AND h.project_id IN ({placeholders}) \
             ORDER BY h.server_seq ASC LIMIT ?{limit_idx}"
        );
        let mut bind_vals: Vec<SqlValue> = Vec::with_capacity(2 + allowed.len());
        bind_vals.push(SqlValue::Text(query.org_id.to_string()));
        for pid in allowed {
            bind_vals.push(SqlValue::Text(pid.clone()));
        }
        bind_vals.push(SqlValue::Integer(limit as i64));
        let mut head_stmt = conn.prepare(&sql)?;
        let mut rows = head_stmt.query(params_from_iter(bind_vals))?;
        while let Some(r) = rows.next()? {
            head_rows.push((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
                r.get(8)?,
                r.get(9)?,
                r.get(10)?,
                r.get(11)?,
            ));
        }
    } else {
        let mut head_stmt = conn.prepare_cached(
            "SELECT h.project_id, h.session_id, h.head_id, COALESCE(s.title, h.session_id), h.harness, \
                    h.owner_device_id, h.head_snapshot_hash, h.tip_turn_hash, h.pack_hash, h.server_seq, h.updated_at, \
                    p.enc_tier \
             FROM server_session_heads h \
             JOIN server_projects p ON p.org_id = h.org_id AND p.project_id = h.project_id \
             LEFT JOIN server_sessions s ON s.org_id = h.org_id AND s.project_id = h.project_id AND s.session_id = h.session_id \
             WHERE h.org_id = ?1 \
               AND (?2 IS NULL OR h.project_id = ?2) \
             ORDER BY h.server_seq ASC LIMIT ?3",
        )?;
        let mut rows = head_stmt.query(params![
            query.org_id.as_str(),
            query.project_id.as_ref().map(ProjectId::as_str),
            limit as i64,
        ])?;
        while let Some(r) = rows.next()? {
            head_rows.push((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
                r.get(8)?,
                r.get(9)?,
                r.get(10)?,
                r.get(11)?,
            ));
        }
    }

    let mut turn_stmt = conn.prepare_cached(
        "SELECT turn_hash, role, source_harness, content_text, code_commit_sha, code_branch, pr_url, created_at, hlc \
         FROM server_turns \
         WHERE org_id = ?1 AND project_id = ?2 AND session_id = ?3 AND head_id = ?4 \
         ORDER BY hlc ASC",
    )?;

    let mut out = Vec::with_capacity(head_rows.len());
    for (
        pid_str,
        sid_str,
        hid_str,
        title,
        harness,
        owner_device_id,
        snapshot_hash,
        tip_turn_hash,
        pack_hash,
        server_seq,
        updated_at,
        enc_tier_str,
    ) in head_rows
    {
        let mut turns = Vec::new();
        let mut latest_commit: Option<String> = None;
        let mut latest_branch: Option<String> = None;
        let mut latest_pr: Option<String> = None;

        // Only attach plaintext turns for Enterprise KMS projects (zero-knowledge guard).
        if enc_tier_str == EncTier::EnterpriseKms.as_str() {
            let mut t_rows =
                turn_stmt.query(params![query.org_id.as_str(), &pid_str, &sid_str, &hid_str])?;
            while let Some(tr) = t_rows.next()? {
                let th_str: String = tr.get(0)?;
                let c_sha: Option<String> = tr.get(4)?;
                let c_branch: Option<String> = tr.get(5)?;
                let pr_u: Option<String> = tr.get(6)?;
                if c_sha.is_some() {
                    latest_commit = c_sha.clone();
                }
                if c_branch.is_some() {
                    latest_branch = c_branch.clone();
                }
                if pr_u.is_some() {
                    latest_pr = pr_u.clone();
                }
                turns.push(TrajectoryTurn {
                    turn_hash: ContentHash::parse(th_str)?,
                    role: tr.get(1)?,
                    source_harness: tr.get(2)?,
                    content_text: tr.get(3)?,
                    code_commit_sha: c_sha,
                    code_branch: c_branch,
                    pr_url: pr_u,
                    created_at: tr.get(7)?,
                    hlc: tr.get(8)?,
                });
            }
        }

        out.push(TrajectoryRecord {
            org_id: query.org_id.clone(),
            project_id: ProjectId::new(pid_str)?,
            session_id: SessionId::from_str(&sid_str)?,
            head_id: HeadId::parse(hid_str)?,
            title,
            harness,
            owner_device_id,
            snapshot_hash,
            tip_turn_hash,
            pack_hash,
            code_commit_sha: latest_commit,
            code_branch: latest_branch,
            pr_url: latest_pr,
            server_seq: server_seq.max(0) as u64,
            updated_at,
            turns,
        });
    }

    Ok(out)
}

fn now_iso8601_utc() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

// ---------------------------------------------------------------------------
// CatalogStore Trait Implementation
// ---------------------------------------------------------------------------

#[async_trait::async_trait]
impl CatalogStore for SqliteCatalogStore {
    fn driver_name(&self) -> &'static str {
        "sqlite"
    }

    async fn health_check(&self) -> ServerResult<()> {
        if let Some(ref pool) = self.readers {
            pool.with_conn(query_health_check).await
        } else {
            self.send_cmd(DbCommand::HealthCheck).await
        }
    }

    async fn upsert_token(&self, record: TokenRecord) -> ServerResult<()> {
        self.send_cmd(|tx| DbCommand::UpsertToken(record, tx)).await
    }

    async fn revoke_token_by_actor(&self, org_id: &OrgId, actor_id: &str) -> ServerResult<usize> {
        let oid = org_id.clone();
        let aid = actor_id.to_string();
        self.send_cmd(|tx| DbCommand::RevokeTokenByActor(oid, aid, tx))
            .await
    }

    async fn upsert_rbac_grant(&self, grant: RbacGrantRecord) -> ServerResult<()> {
        self.send_cmd(|tx| DbCommand::UpsertRbacGrant(grant, tx))
            .await
    }

    async fn revoke_rbac_grant(
        &self,
        org_id: &OrgId,
        actor_id: &str,
        project_id: &str,
        role: Option<Role>,
    ) -> ServerResult<usize> {
        let oid = org_id.clone();
        let aid = actor_id.to_string();
        let pid = project_id.to_string();
        self.send_cmd(|tx| DbCommand::RevokeRbacGrant(oid, aid, pid, role, tx))
            .await
    }

    async fn authenticate_token_hash(&self, token_hash: &str) -> ServerResult<Option<Principal>> {
        let th = token_hash.to_string();
        if let Some(ref pool) = self.readers {
            pool.with_conn(move |conn| query_authenticate_token_hash(conn, &th))
                .await
        } else {
            self.send_cmd(|tx| DbCommand::AuthenticateTokenHash(th, tx))
                .await
        }
    }

    async fn set_project_enc_tier(
        &self,
        org_id: &OrgId,
        project_id: &ProjectId,
        name: Option<&str>,
        enc_tier: EncTier,
    ) -> ServerResult<()> {
        let oid = org_id.clone();
        let pid = project_id.clone();
        let nm = name.map(ToString::to_string);
        self.send_cmd(|tx| DbCommand::SetProjectEncTier(oid, pid, nm, enc_tier, tx))
            .await
    }

    async fn get_project_enc_tier(
        &self,
        org_id: &OrgId,
        project_id: &ProjectId,
    ) -> ServerResult<Option<EncTier>> {
        let oid = org_id.clone();
        let pid = project_id.clone();
        if let Some(ref pool) = self.readers {
            pool.with_conn(move |conn| query_get_project_enc_tier(conn, &oid, &pid))
                .await
        } else {
            self.send_cmd(|tx| DbCommand::GetProjectEncTier(oid, pid, tx))
                .await
        }
    }

    async fn check_objects_present(
        &self,
        org_id: &OrgId,
        project_id: Option<&ProjectId>,
        items: &[(ObjectKind, ContentHash)],
    ) -> ServerResult<HashSet<(ObjectKind, ContentHash)>> {
        let oid = org_id.clone();
        let pid = project_id.cloned();
        let owned = items.to_vec();
        if let Some(ref pool) = self.readers {
            pool.with_conn(move |conn| query_check_objects_present(conn, &oid, pid.as_ref(), &owned))
                .await
        } else {
            self.send_cmd(|tx| DbCommand::CheckObjectsPresent(oid, pid, owned, tx))
                .await
        }
    }

    async fn get_e2ee_vault_key(
        &self,
        org_id: &OrgId,
        scope_key: &str,
    ) -> ServerResult<Option<VaultKeyMeta>> {
        let oid = org_id.clone();
        let sk = scope_key.to_string();
        if let Some(ref pool) = self.readers {
            pool.with_conn(move |conn| query_get_e2ee_vault_key(conn, &oid, &sk))
                .await
        } else {
            self.send_cmd(|tx| DbCommand::GetE2eeVaultKey(oid, sk, tx))
                .await
        }
    }

    async fn put_or_get_e2ee_vault_key(
        &self,
        org_id: &OrgId,
        scope_key: &str,
        meta: VaultKeyMeta,
        actor_id: &str,
    ) -> ServerResult<(VaultKeyMeta, bool)> {
        let oid = org_id.clone();
        let sk = scope_key.to_string();
        let aid = actor_id.to_string();
        self.send_cmd(|tx| DbCommand::PutOrGetE2eeVaultKey(oid, sk, meta, aid, tx))
            .await
    }

    async fn commit_push(&self, input: PushCommitInput) -> ServerResult<PushCommitResult> {
        self.send_cmd(|tx| DbCommand::CommitPush(input, tx)).await
    }

    async fn pull_events(&self, query: PullQuery) -> ServerResult<PullBatch> {
        if let Some(ref pool) = self.readers {
            pool.with_conn(move |conn| query_pull_events(conn, &query))
                .await
        } else {
            self.send_cmd(|tx| DbCommand::PullEvents(query, tx)).await
        }
    }

    async fn search(&self, query: SearchQuery) -> ServerResult<SearchResponse> {
        if let Some(ref pool) = self.readers {
            pool.with_conn(move |conn| query_search(conn, &query)).await
        } else {
            self.send_cmd(|tx| DbCommand::Search(query, tx)).await
        }
    }

    async fn ensure_active_kek(
        &self,
        org_id: &OrgId,
        kek_ref: &str,
        kek_material_b64: &str,
    ) -> ServerResult<KmsKekRecord> {
        let oid = org_id.clone();
        let kr = kek_ref.to_string();
        let mat = kek_material_b64.to_string();
        self.send_cmd(|tx| DbCommand::EnsureActiveKek(oid, kr, mat, tx))
            .await
    }

    async fn get_kek(&self, org_id: &OrgId, kek_ref: &str) -> ServerResult<Option<KmsKekRecord>> {
        let oid = org_id.clone();
        let kr = kek_ref.to_string();
        if let Some(ref pool) = self.readers {
            pool.with_conn(move |conn| query_get_kek(conn, &oid, &kr))
                .await
        } else {
            self.send_cmd(|tx| DbCommand::GetKek(oid, kr, tx)).await
        }
    }

    async fn shred_kek(
        &self,
        org_id: &OrgId,
        kek_ref: &str,
        actor_id: &str,
        reason: Option<&str>,
    ) -> ServerResult<bool> {
        let oid = org_id.clone();
        let kr = kek_ref.to_string();
        let aid = actor_id.to_string();
        let rsn = reason.map(ToString::to_string);
        self.send_cmd(|tx| DbCommand::ShredKek(oid, kr, aid, rsn, tx))
            .await
    }

    async fn list_vault_keys_for_scope(
        &self,
        org_id: &OrgId,
        scope_type: &str,
        scope_id: &str,
    ) -> ServerResult<Vec<VaultKeyMeta>> {
        let oid = org_id.clone();
        let st = scope_type.to_string();
        let sid = scope_id.to_string();
        if let Some(ref pool) = self.readers {
            pool.with_conn(move |conn| query_list_vault_keys_for_scope(conn, &oid, &st, &sid))
                .await
        } else {
            self.send_cmd(|tx| DbCommand::ListVaultKeysForScope(oid, st, sid, tx))
                .await
        }
    }

    async fn get_vault_key(
        &self,
        org_id: &OrgId,
        key_id: &str,
    ) -> ServerResult<Option<VaultKeyMeta>> {
        let oid = org_id.clone();
        let kid = key_id.to_string();
        if let Some(ref pool) = self.readers {
            pool.with_conn(move |conn| query_get_vault_key(conn, &oid, &kid))
                .await
        } else {
            self.send_cmd(|tx| DbCommand::GetVaultKey(oid, kid, tx))
                .await
        }
    }

    async fn insert_rotated_vault_key(
        &self,
        org_id: &OrgId,
        meta: VaultKeyMeta,
    ) -> ServerResult<Option<String>> {
        let oid = org_id.clone();
        self.send_cmd(|tx| DbCommand::InsertRotatedVaultKey(oid, meta, tx))
            .await
    }

    async fn revoke_vault_key(&self, org_id: &OrgId, key_id: &str) -> ServerResult<bool> {
        let oid = org_id.clone();
        let kid = key_id.to_string();
        self.send_cmd(|tx| DbCommand::RevokeVaultKey(oid, kid, tx))
            .await
    }

    async fn revoke_kms_principal(
        &self,
        org_id: &OrgId,
        actor_id: &str,
        kek_ref: &str,
        revoked_by: &str,
        reason: Option<&str>,
    ) -> ServerResult<()> {
        let oid = org_id.clone();
        let aid = actor_id.to_string();
        let kr = kek_ref.to_string();
        let rb = revoked_by.to_string();
        let rsn = reason.map(ToString::to_string);
        self.send_cmd(|tx| DbCommand::RevokeKmsPrincipal(oid, aid, kr, rb, rsn, tx))
            .await
    }

    async fn is_kms_principal_revoked(
        &self,
        org_id: &OrgId,
        actor_id: &str,
        kek_ref: &str,
    ) -> ServerResult<bool> {
        let oid = org_id.clone();
        let aid = actor_id.to_string();
        let kr = kek_ref.to_string();
        if let Some(ref pool) = self.readers {
            pool.with_conn(move |conn| query_is_kms_principal_revoked(conn, &oid, &aid, &kr))
                .await
        } else {
            self.send_cmd(|tx| DbCommand::IsKmsPrincipalRevoked(oid, aid, kr, tx))
                .await
        }
    }

    async fn append_audit(&self, entry: NewAuditEntry) -> ServerResult<AuditLogEntry> {
        self.send_cmd(|tx| DbCommand::AppendAudit(entry, tx)).await
    }

    async fn list_audit(
        &self,
        org_id: &OrgId,
        after_seq: u64,
        limit: usize,
    ) -> ServerResult<Vec<AuditLogEntry>> {
        let oid = org_id.clone();
        if let Some(ref pool) = self.readers {
            pool.with_conn(move |conn| query_list_audit(conn, &oid, after_seq, limit))
                .await
        } else {
            self.send_cmd(|tx| DbCommand::ListAudit(oid, after_seq, limit, tx))
                .await
        }
    }

    async fn export_trajectories(
        &self,
        query: TrajectoryExportQuery,
    ) -> ServerResult<Vec<TrajectoryRecord>> {
        if let Some(ref pool) = self.readers {
            pool.with_conn(move |conn| query_export_trajectories(conn, &query))
                .await
        } else {
            self.send_cmd(|tx| DbCommand::ExportTrajectories(query, tx))
                .await
        }
    }
}
