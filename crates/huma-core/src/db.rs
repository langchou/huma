//! SQLite WAL + FTS5 local index engine (`~/.huma/v2/index.db`, `PHASE1_SPEC.md` §3).
//!
//! Owns the embedded `0001_initial_v2.sql` schema migration, connection PRAGMAs, thread-safe
//! [`V2Database`] handle, transactional [`DbTx`] operations for every v2 table, causal DAG
//! ancestry traversal, OR-Set tags, and hybrid FTS5 trigram + short-query `LIKE` search.

use crate::error::{CoreError, CoreResult};
use crate::hlc::Hlc;
use crate::ids::{ContentHash, HarnessId, HeadId, OrgId, ProjectId, SessionId};
use crate::model::{
    ArtifactEntry, ArtifactKind, CodeProvenance, DlpActionTaken, DlpAuditEvent, DlpStatus,
    DlpTargetKind, EncTier, ForkReason, HeadForkOrigin, HeadStatus, KeyScope, LocalHeadBinding,
    Project, ProjectKind, Session, SessionHead, SessionVisibility, SnapshotKind, SnapshotObject,
    TokenUsage, TurnObject, TurnRole, TurnStatus, TurnType, VaultKeyMeta, VaultKeyStatus,
};
use crate::packfile::{PackClass, PackObjectLoc};
use chrono::Utc;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, Row, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap, HashSet, VecDeque};
use std::fs;
use std::path::Path;
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use uuid::Uuid;

/// Initial v2 schema migration version (`0001_initial_v2.sql`).
pub const INITIAL_SCHEMA_VERSION: u32 = 1;

/// Migration version adding `HPAK1` packfile location columns on `remote_objects` (`0002_packfile_locations.sql`).
pub const PACKFILE_LOCATIONS_SCHEMA_VERSION: u32 = 2;

/// Migration version adding `turns.content_bytes` and performance covering/lookup indexes (`0003_perf_indexes.sql`).
pub const PERF_INDEXES_SCHEMA_VERSION: u32 = 3;

/// Latest active v2 SQLite schema version.
pub const CURRENT_SCHEMA_VERSION: u32 = PERF_INDEXES_SCHEMA_VERSION;

/// Embedded initial v2 SQLite DDL (`PHASE1_SPEC.md` §3.2).
pub const MIGRATION_0001_INITIAL_V2: &str = include_str!("migrations/0001_initial_v2.sql");

/// Embedded Plan C packfile-location migration DDL (`0002_packfile_locations.sql`).
pub const MIGRATION_0002_PACKFILE_LOCATIONS: &str =
    include_str!("migrations/0002_packfile_locations.sql");

/// Embedded performance covering-indexes & `turns.content_bytes` migration DDL (`0003_perf_indexes.sql`).
pub const MIGRATION_0003_PERF_INDEXES: &str = include_str!("migrations/0003_perf_indexes.sql");

/// Maximum UTF-8 byte length indexed into `fts_turns` for bulky raw tool/system turns
/// (`ToolResult`, `ToolCall`, `SystemEvent`). Keeps `turns.content_text` 100% lossless while
/// preventing multi-hundred-KiB base64/log dumps from inflating FTS5 trigram tables.
pub const FTS_TOOL_TURN_MAX_BYTES: usize = 16 * 1024;

// ---------------------------------------------------------------------------
// Query, Filter & Auxiliary Record DTOs
// ---------------------------------------------------------------------------

/// Paginated filter for [`V2Database::list_sessions`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionListFilter {
    pub org_id: Option<OrgId>,
    pub project_id: Option<ProjectId>,
    pub harness: Option<HarnessId>,
    pub include_archived: bool,
    pub limit: usize,
    pub offset: usize,
}

impl Default for SessionListFilter {
    fn default() -> Self {
        Self {
            org_id: None,
            project_id: None,
            harness: None,
            include_archived: false,
            limit: 50,
            offset: 0,
        }
    }
}

/// Paginated session listing row enriched with multi-head counts and latest activity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionListItem {
    pub session: Session,
    pub head_count: u64,
    pub active_head_count: u64,
    pub total_turn_count: u64,
    pub harnesses: Vec<HarnessId>,
    pub latest_activity_at: Option<String>,
}

/// Strict causal ancestry summary for a single [`SessionHead`], used for head-scoped
/// turn deduplication without ever crossing into sibling heads (`PHASE1_SPEC.md` §6 Step 3).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HeadAncestorSet {
    pub tip_turn_hash: Option<ContentHash>,
    pub turn_hashes: HashSet<ContentHash>,
    /// Keyed by `(source_harness, step_index)` so cross-harness handoff heads never collide
    /// on native step indices starting back at 0.
    pub harness_step_indices: HashSet<(HarnessId, u64)>,
    pub chain_len: u64,
}

/// Row representation for the `local_chunks` table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalChunkRecord {
    pub chunk_hash: ContentHash,
    pub raw_bytes: u64,
    pub wire_bytes: u64,
    pub cached_locally: bool,
    pub last_accessed_at: String,
    pub created_at: String,
}

/// Row representation for the `remote_objects` existence & packfile-location cache table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteObjectRecord {
    pub remote_name: String,
    /// One of `"chunk"`, `"pack"`, `"wal"`, `"epoch"`.
    pub object_kind: String,
    pub object_hash: String,
    pub wire_bytes: u64,
    pub synced_at: String,
    /// Optional `HPAK1` container key (e.g. `v2/packfiles/text/<id>.hpak`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub packfile_key: Option<String>,
    /// Byte offset inside the packfile (`>= 16` file offset for Mirror; uncompressed offset for Text).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pack_offset: Option<u64>,
    /// Byte length of the entry inside the packfile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pack_length: Option<u32>,
    /// Packfile class (`"text"` or `"mirror"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pack_class: Option<PackClass>,
}

impl RemoteObjectRecord {
    /// Builds a standalone (non-packfile) remote object existence record.
    pub fn standalone(
        remote_name: impl Into<String>,
        object_kind: impl Into<String>,
        object_hash: impl Into<String>,
        wire_bytes: u64,
        synced_at: impl Into<String>,
    ) -> Self {
        Self {
            remote_name: remote_name.into(),
            object_kind: object_kind.into(),
            object_hash: object_hash.into(),
            wire_bytes,
            synced_at: synced_at.into(),
            packfile_key: None,
            pack_offset: None,
            pack_length: None,
            pack_class: None,
        }
    }

    /// Builds a packfile-backed remote object record from a [`PackObjectLoc`].
    pub fn from_pack_loc(
        remote_name: impl Into<String>,
        loc: &PackObjectLoc,
        synced_at: impl Into<String>,
    ) -> Self {
        Self {
            remote_name: remote_name.into(),
            object_kind: loc.object_kind.clone(),
            object_hash: loc.object_hash.clone(),
            wire_bytes: loc.wire_bytes,
            synced_at: synced_at.into(),
            packfile_key: Some(loc.packfile_key.clone()),
            pack_offset: Some(loc.offset),
            pack_length: Some(loc.length),
            pack_class: Some(loc.pack_class),
        }
    }
}

/// Aggregated packfile container record returned by [`V2Database::list_remote_packfiles`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemotePackfileSummary {
    pub remote_name: String,
    pub packfile_key: String,
    pub pack_class: Option<PackClass>,
    pub object_count: u64,
    pub total_wire_bytes: u64,
    pub latest_synced_at: String,
}

/// Row representation for the `sync_cursors` table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncCursorRecord {
    pub remote_name: String,
    /// One of `"epoch"`, `"writer_wal"`, `"server_project"`.
    pub scope_type: String,
    pub scope_key: String,
    pub cursor_value: String,
    pub updated_at: String,
}

/// Row representation for the `outbox_events` crash-safe queue table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutboxEventRecord {
    pub event_id: Uuid,
    /// One of `"project_upsert"`, `"session_upsert"`, `"head_advance"`, `"tag_delta"`, `"pack_ready"`.
    pub event_type: String,
    pub session_id: Option<SessionId>,
    pub head_id: Option<HeadId>,
    pub pack_hash: Option<ContentHash>,
    pub payload_json: String,
    pub hlc: Hlc,
    /// Map of `remote_name -> uploaded_at` ISO timestamp.
    pub uploaded_mask: BTreeMap<String, String>,
    pub created_at: String,
}

/// Matching session returned by [`V2Database::search_sessions_and_turns`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSearchHit {
    pub session_id: SessionId,
    pub project_id: ProjectId,
    pub title: String,
    pub display_slug: String,
    pub origin_harness: HarnessId,
    pub updated_hlc: Hlc,
    pub score: f64,
}

/// Matching turn returned by [`V2Database::search_sessions_and_turns`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnSearchHit {
    pub turn_hash: ContentHash,
    pub session_id: SessionId,
    pub role: TurnRole,
    pub source_harness: HarnessId,
    pub content_preview: String,
    pub created_at: String,
    pub hlc: Hlc,
    pub score: f64,
}

/// Combined full-text search results across sessions and turns.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchResults {
    pub sessions: Vec<SessionSearchHit>,
    pub turns: Vec<TurnSearchHit>,
    /// `true` when FTS5 `trigram` index was used (`query.chars().count() >= 3`); `false` for `LIKE` fallback.
    pub used_fts5: bool,
}

// ---------------------------------------------------------------------------
// V2Database Handle
// ---------------------------------------------------------------------------

/// Thread-safe SQLite WAL + FTS5 local index database (`~/.huma/v2/index.db`).
#[derive(Debug)]
pub struct V2Database {
    conn: Mutex<Connection>,
    read_conn: Option<Mutex<Connection>>,
    write_generation: AtomicU64,
}

impl V2Database {
    /// Opens or creates `path`, configures WAL PRAGMAs (§3.1), and runs pending migrations.
    ///
    /// After migrations complete, opens a dedicated read-only WAL connection (`read_conn`) so
    /// concurrent reads never block behind active write transactions on the writer mutex.
    pub fn open(path: impl AsRef<Path>) -> CoreResult<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let conn = Connection::open(path)?;
        apply_rw_pragmas(&conn)?;
        let mut db = Self {
            conn: Mutex::new(conn),
            read_conn: None,
            write_generation: AtomicU64::new(0),
        };
        db.run_migrations()?;
        db.init_temp_fts_vocab()?;

        let ro_conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        apply_ro_pragmas(&ro_conn)?;
        init_temp_fts_vocab_on(&ro_conn)?;
        ro_conn.execute_batch("PRAGMA query_only = ON;")?;
        db.read_conn = Some(Mutex::new(ro_conn));

        Ok(db)
    }

    /// Opens a fresh in-memory database with full v2 schema applied (for tests & ephemeral runs).
    pub fn open_in_memory() -> CoreResult<Self> {
        let conn = Connection::open_in_memory()?;
        apply_rw_pragmas(&conn)?;
        let db = Self {
            conn: Mutex::new(conn),
            read_conn: None,
            write_generation: AtomicU64::new(0),
        };
        db.run_migrations()?;
        db.init_temp_fts_vocab()?;
        Ok(db)
    }

    /// Opens an existing v2 database in read-only mode with safe PRAGMAs.
    pub fn open_readonly(path: impl AsRef<Path>) -> CoreResult<Self> {
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        apply_ro_pragmas(&conn)?;
        let _ = init_temp_fts_vocab_on(&conn);
        let _ = conn.execute_batch("PRAGMA query_only = ON;");
        Ok(Self {
            conn: Mutex::new(conn),
            read_conn: None,
            write_generation: AtomicU64::new(0),
        })
    }

    fn init_temp_fts_vocab(&self) -> CoreResult<()> {
        let conn = self.lock_conn();
        init_temp_fts_vocab_on(&conn)
    }

    fn lock_conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().expect("V2Database mutex poisoned")
    }

    fn lock_read_conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        match &self.read_conn {
            Some(ro) => ro.lock().expect("V2Database read mutex poisoned"),
            None => self.lock_conn(),
        }
    }

    /// Monotonically increasing counter incremented immediately after every committed write
    /// transaction executed via [`V2Database::with_immediate_tx`].
    pub fn write_generation(&self) -> u64 {
        self.write_generation.load(Ordering::Acquire)
    }

    /// Executes `f` inside a single atomic SQLite `IMMEDIATE` transaction.
    /// Automatically rolls back if `f` returns `Err`.
    pub fn with_immediate_tx<T>(
        &self,
        f: impl FnOnce(&DbTx<'_>) -> CoreResult<T>,
    ) -> CoreResult<T> {
        let mut conn = self.lock_conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let result = {
            let db_tx = DbTx::new(&tx);
            f(&db_tx)?
        };
        tx.commit()?;
        self.write_generation.fetch_add(1, Ordering::Release);
        Ok(result)
    }

    /// Executes a read-only query closure against the dedicated WAL reader connection when
    /// available (falling back to the primary connection for in-memory or read-only handles).
    pub fn with_read_connection<T>(
        &self,
        f: impl FnOnce(&Connection) -> CoreResult<T>,
    ) -> CoreResult<T> {
        let conn = self.lock_read_conn();
        f(&conn)
    }

    /// Executes a read or custom query closure with direct access to `&Connection`.
    pub fn with_raw_connection<T>(
        &self,
        f: impl FnOnce(&Connection) -> CoreResult<T>,
    ) -> CoreResult<T> {
        let conn = self.lock_conn();
        f(&conn)
    }

    /// Applies any pending embedded migrations idempotently and returns the active schema version.
    pub fn run_migrations(&self) -> CoreResult<u32> {
        let mut conn = self.lock_conn();
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS schema_migrations (
                version      INTEGER PRIMARY KEY,
                applied_at   TEXT NOT NULL
            );",
        )?;

        let current: u32 = conn
            .query_row(
                "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
                [],
                |row| row.get(0),
            )?;

        if current < INITIAL_SCHEMA_VERSION {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute_batch(MIGRATION_0001_INITIAL_V2)?;
            let now = Utc::now().to_rfc3339();
            tx.execute(
                "INSERT OR IGNORE INTO schema_migrations(version, applied_at) VALUES (?1, ?2)",
                params![INITIAL_SCHEMA_VERSION, now],
            )?;
            tx.commit()?;
        }

        if current < PACKFILE_LOCATIONS_SCHEMA_VERSION {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let existing_cols = table_columns(&tx, "remote_objects")?;
            for (col_name, col_type) in [
                ("packfile_key", "TEXT"),
                ("pack_offset", "INTEGER"),
                ("pack_length", "INTEGER"),
                ("pack_class", "TEXT"),
            ] {
                if !existing_cols.contains(col_name) {
                    tx.execute(
                        &format!("ALTER TABLE remote_objects ADD COLUMN {col_name} {col_type}"),
                        [],
                    )?;
                }
            }
            tx.execute_batch(
                "CREATE INDEX IF NOT EXISTS idx_remote_objects_packfile
                 ON remote_objects(remote_name, packfile_key)
                 WHERE packfile_key IS NOT NULL;",
            )?;
            let now = Utc::now().to_rfc3339();
            tx.execute(
                "INSERT OR IGNORE INTO schema_migrations(version, applied_at) VALUES (?1, ?2)",
                params![PACKFILE_LOCATIONS_SCHEMA_VERSION, now],
            )?;
            tx.commit()?;
        }

        if current < PERF_INDEXES_SCHEMA_VERSION {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let existing_cols = table_columns(&tx, "turns")?;
            if !existing_cols.contains("content_bytes") {
                tx.execute(
                    "ALTER TABLE turns ADD COLUMN content_bytes INTEGER NOT NULL DEFAULT 0",
                    [],
                )?;
            }
            tx.execute(
                "UPDATE turns
                 SET content_bytes = COALESCE(
                     LENGTH(CAST(content_text AS BLOB)),
                     LENGTH(CAST(content_preview AS BLOB)),
                     0
                 )
                 WHERE content_bytes = 0",
                [],
            )?;
            tx.execute_batch(
                "CREATE INDEX IF NOT EXISTS idx_turns_created_session_bytes
                     ON turns(created_at, session_id, content_bytes);
                 CREATE INDEX IF NOT EXISTS idx_turns_pack_hash
                     ON turns(pack_hash)
                     WHERE pack_hash IS NOT NULL;
                 CREATE INDEX IF NOT EXISTS idx_snapshots_pack_hash
                     ON snapshots(pack_hash)
                     WHERE pack_hash IS NOT NULL;
                 CREATE INDEX IF NOT EXISTS idx_outbox_event_type_hlc
                     ON outbox_events(event_type, hlc ASC);
                 CREATE INDEX IF NOT EXISTS idx_sessions_origin_harness
                     ON sessions(origin_harness, session_id);
                 CREATE INDEX IF NOT EXISTS idx_turns_session_synthesize
                     ON turns(session_id, hlc ASC, seq_hint ASC)
                     WHERE turn_type = 'synthesize';",
            )?;
            let now = Utc::now().to_rfc3339();
            tx.execute(
                "INSERT OR IGNORE INTO schema_migrations(version, applied_at) VALUES (?1, ?2)",
                params![PERF_INDEXES_SCHEMA_VERSION, now],
            )?;
            tx.commit()?;
        }

        let version: u32 = conn.query_row(
            "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
            [],
            |row| row.get(0),
        )?;
        Ok(version)
    }

    pub fn schema_version(&self) -> CoreResult<u32> {
        self.with_read_connection(|conn| DbTx::new(conn).schema_version())
    }

    // -- Projects --

    pub fn upsert_project(&self, project: &Project) -> CoreResult<Project> {
        self.with_immediate_tx(|tx| tx.upsert_project(project))
    }

    pub fn get_project(&self, project_id: &ProjectId) -> CoreResult<Option<Project>> {
        self.with_read_connection(|conn| DbTx::new(conn).get_project(project_id))
    }

    pub fn list_projects(&self, org_id: Option<&OrgId>) -> CoreResult<Vec<Project>> {
        self.with_read_connection(|conn| DbTx::new(conn).list_projects(org_id))
    }

    // -- Sessions --

    pub fn upsert_session(&self, session: &Session) -> CoreResult<Session> {
        self.with_immediate_tx(|tx| tx.upsert_session(session))
    }

    pub fn get_session(&self, session_id: SessionId) -> CoreResult<Option<Session>> {
        self.with_read_connection(|conn| DbTx::new(conn).get_session(session_id))
    }

    pub fn find_session_by_origin(
        &self,
        project_id: &ProjectId,
        origin_harness: HarnessId,
        origin_conversation_id: &str,
    ) -> CoreResult<Option<Session>> {
        self.with_read_connection(|conn| {
            DbTx::new(conn).find_session_by_origin(
                project_id,
                origin_harness,
                origin_conversation_id,
            )
        })
    }

    pub fn list_sessions(&self, filter: &SessionListFilter) -> CoreResult<Vec<SessionListItem>> {
        self.with_read_connection(|conn| DbTx::new(conn).list_sessions(filter))
    }

    pub fn count_sessions(&self, project_id: Option<&ProjectId>) -> CoreResult<u64> {
        self.with_read_connection(|conn| DbTx::new(conn).count_sessions(project_id))
    }

    pub fn count_sessions_by_project(&self) -> CoreResult<HashMap<String, u64>> {
        self.with_read_connection(|conn| DbTx::new(conn).count_sessions_by_project())
    }

    // -- Session Heads & Causal DAG --

    pub fn upsert_head(&self, head: &SessionHead) -> CoreResult<SessionHead> {
        self.with_immediate_tx(|tx| tx.upsert_head(head))
    }

    pub fn get_head(
        &self,
        session_id: SessionId,
        head_id: &HeadId,
    ) -> CoreResult<Option<SessionHead>> {
        self.with_read_connection(|conn| DbTx::new(conn).get_head(session_id, head_id))
    }

    pub fn list_heads(&self, session_id: SessionId) -> CoreResult<Vec<SessionHead>> {
        self.with_read_connection(|conn| DbTx::new(conn).list_heads(session_id))
    }

    pub fn list_all_heads_grouped(&self) -> CoreResult<HashMap<SessionId, Vec<SessionHead>>> {
        self.with_read_connection(|conn| DbTx::new(conn).list_all_heads_grouped())
    }

    pub fn find_heads_by_project_and_conversation(
        &self,
        project_id: &ProjectId,
        harness: HarnessId,
        source_conversation_id: &str,
    ) -> CoreResult<Vec<SessionHead>> {
        self.with_read_connection(|conn| {
            DbTx::new(conn).find_heads_by_project_and_conversation(
                project_id,
                harness,
                source_conversation_id,
            )
        })
    }

    pub fn get_head_turn_chain(
        &self,
        session_id: SessionId,
        head_id: &HeadId,
    ) -> CoreResult<Vec<TurnObject>> {
        self.with_read_connection(|conn| DbTx::new(conn).get_head_turn_chain(session_id, head_id))
    }

    pub fn get_turn_ancestry_from_tip(
        &self,
        tip_turn_hash: &ContentHash,
    ) -> CoreResult<Vec<TurnObject>> {
        self.with_read_connection(|conn| DbTx::new(conn).get_turn_ancestry_from_tip(tip_turn_hash))
    }

    pub fn get_head_ancestor_step_set(
        &self,
        session_id: SessionId,
        head_id: &HeadId,
    ) -> CoreResult<HeadAncestorSet> {
        self.with_read_connection(|conn| {
            DbTx::new(conn).get_head_ancestor_step_set(session_id, head_id)
        })
    }

    // -- Local Head Bindings --

    pub fn find_binding(
        &self,
        harness: HarnessId,
        source_conversation_id: &str,
    ) -> CoreResult<Option<LocalHeadBinding>> {
        self.with_read_connection(|conn| {
            DbTx::new(conn).find_binding(harness, source_conversation_id)
        })
    }

    pub fn list_all_bindings_map(
        &self,
    ) -> CoreResult<HashMap<(HarnessId, String), LocalHeadBinding>> {
        self.with_read_connection(|conn| DbTx::new(conn).list_all_bindings_map())
    }

    pub fn upsert_binding(&self, binding: &LocalHeadBinding) -> CoreResult<()> {
        self.with_immediate_tx(|tx| tx.upsert_binding(binding))
    }

    pub fn delete_binding(
        &self,
        harness: HarnessId,
        source_conversation_id: &str,
    ) -> CoreResult<bool> {
        self.with_immediate_tx(|tx| tx.delete_binding(harness, source_conversation_id))
    }

    pub fn list_bindings_for_session(
        &self,
        session_id: SessionId,
    ) -> CoreResult<Vec<LocalHeadBinding>> {
        self.with_read_connection(|conn| DbTx::new(conn).list_bindings_for_session(session_id))
    }

    // -- Turns & Turn Parents --

    pub fn insert_turn(&self, turn: &TurnObject) -> CoreResult<bool> {
        self.with_immediate_tx(|tx| tx.insert_turn(turn))
    }

    pub fn get_turn(&self, turn_hash: &ContentHash) -> CoreResult<Option<TurnObject>> {
        self.with_read_connection(|conn| DbTx::new(conn).get_turn(turn_hash))
    }

    pub fn list_turns_for_session(&self, session_id: SessionId) -> CoreResult<Vec<TurnObject>> {
        self.with_read_connection(|conn| DbTx::new(conn).list_turns_for_session(session_id))
    }

    pub fn list_synthesize_turns_for_session(
        &self,
        session_id: SessionId,
    ) -> CoreResult<Vec<TurnObject>> {
        self.with_read_connection(|conn| {
            DbTx::new(conn).list_synthesize_turns_for_session(session_id)
        })
    }

    // -- Snapshots & Snapshot Artifacts --

    pub fn insert_snapshot(&self, snapshot: &SnapshotObject) -> CoreResult<bool> {
        self.with_immediate_tx(|tx| tx.insert_snapshot(snapshot))
    }

    pub fn get_snapshot(&self, snapshot_hash: &ContentHash) -> CoreResult<Option<SnapshotObject>> {
        self.with_read_connection(|conn| DbTx::new(conn).get_snapshot(snapshot_hash))
    }

    pub fn list_snapshots_for_head(
        &self,
        session_id: SessionId,
        head_id: &HeadId,
        limit: usize,
    ) -> CoreResult<Vec<SnapshotObject>> {
        self.with_read_connection(|conn| {
            DbTx::new(conn).list_snapshots_for_head(session_id, head_id, limit)
        })
    }

    // -- Local Chunks & Remote Objects --

    pub fn upsert_local_chunk(&self, chunk: &LocalChunkRecord) -> CoreResult<()> {
        self.with_immediate_tx(|tx| tx.upsert_local_chunk(chunk))
    }

    pub fn get_local_chunk(&self, chunk_hash: &ContentHash) -> CoreResult<Option<LocalChunkRecord>> {
        self.with_read_connection(|conn| DbTx::new(conn).get_local_chunk(chunk_hash))
    }

    pub fn upsert_remote_object(&self, obj: &RemoteObjectRecord) -> CoreResult<()> {
        self.with_immediate_tx(|tx| tx.upsert_remote_object(obj))
    }

    pub fn has_remote_object(
        &self,
        remote_name: &str,
        object_kind: &str,
        object_hash: &str,
    ) -> CoreResult<bool> {
        self.with_read_connection(|conn| {
            DbTx::new(conn).has_remote_object(remote_name, object_kind, object_hash)
        })
    }

    pub fn get_remote_object(
        &self,
        remote_name: &str,
        object_kind: &str,
        object_hash: &str,
    ) -> CoreResult<Option<RemoteObjectRecord>> {
        self.with_read_connection(|conn| {
            DbTx::new(conn).get_remote_object(remote_name, object_kind, object_hash)
        })
    }

    pub fn list_remote_packfiles(
        &self,
        remote_name: &str,
    ) -> CoreResult<Vec<RemotePackfileSummary>> {
        self.with_read_connection(|conn| DbTx::new(conn).list_remote_packfiles(remote_name))
    }

    pub fn list_remote_objects_in_packfile(
        &self,
        remote_name: &str,
        packfile_key: &str,
    ) -> CoreResult<Vec<RemoteObjectRecord>> {
        self.with_read_connection(|conn| {
            DbTx::new(conn).list_remote_objects_in_packfile(remote_name, packfile_key)
        })
    }

    // -- Session Tags (OR-Set) --

    pub fn add_session_tag(&self, session_id: SessionId, tag: &str, hlc: Hlc) -> CoreResult<()> {
        self.with_immediate_tx(|tx| tx.add_session_tag(session_id, tag, hlc))
    }

    pub fn remove_session_tag(
        &self,
        session_id: SessionId,
        tag: &str,
        hlc: Hlc,
    ) -> CoreResult<()> {
        self.with_immediate_tx(|tx| tx.remove_session_tag(session_id, tag, hlc))
    }

    pub fn list_active_session_tags(&self, session_id: SessionId) -> CoreResult<Vec<String>> {
        self.with_read_connection(|conn| DbTx::new(conn).list_active_session_tags(session_id))
    }

    pub fn list_all_active_tags_grouped(&self) -> CoreResult<HashMap<SessionId, Vec<String>>> {
        self.with_read_connection(|conn| DbTx::new(conn).list_all_active_tags_grouped())
    }

    // -- Sync Cursors --

    pub fn upsert_sync_cursor(&self, cursor: &SyncCursorRecord) -> CoreResult<()> {
        self.with_immediate_tx(|tx| tx.upsert_sync_cursor(cursor))
    }

    pub fn get_sync_cursor(
        &self,
        remote_name: &str,
        scope_type: &str,
        scope_key: &str,
    ) -> CoreResult<Option<SyncCursorRecord>> {
        self.with_read_connection(|conn| {
            DbTx::new(conn).get_sync_cursor(remote_name, scope_type, scope_key)
        })
    }

    pub fn list_sync_cursors(&self, remote_name: &str) -> CoreResult<Vec<SyncCursorRecord>> {
        self.with_read_connection(|conn| DbTx::new(conn).list_sync_cursors(remote_name))
    }

    // -- Outbox Events --

    pub fn enqueue_outbox_event(&self, event: &OutboxEventRecord) -> CoreResult<()> {
        self.with_immediate_tx(|tx| tx.enqueue_outbox_event(event))
    }

    pub fn list_pending_outbox_events(
        &self,
        remote_name: &str,
        include_local_only: bool,
        limit: usize,
    ) -> CoreResult<Vec<OutboxEventRecord>> {
        self.with_read_connection(|conn| {
            DbTx::new(conn).list_pending_outbox_events(remote_name, include_local_only, limit)
        })
    }

    /// Fast, lightweight aggregate count returning `(pending_events_count, pending_distinct_sessions_count)`
    /// for `remote_name` (excluding local-only `pack_ready` rows), without deserializing JSON payloads.
    pub fn count_pending_outbox(&self, remote_name: &str) -> CoreResult<(u64, u64)> {
        self.with_read_connection(|conn| DbTx::new(conn).count_pending_outbox(remote_name))
    }

    pub fn list_all_outbox_events(&self, limit: usize) -> CoreResult<Vec<OutboxEventRecord>> {
        self.with_read_connection(|conn| DbTx::new(conn).list_all_outbox_events(limit))
    }

    pub fn mark_outbox_events_uploaded(
        &self,
        event_ids: &[Uuid],
        remote_name: &str,
        uploaded_at: &str,
    ) -> CoreResult<usize> {
        self.with_immediate_tx(|tx| {
            tx.mark_outbox_events_uploaded(event_ids, remote_name, uploaded_at)
        })
    }

    // -- DLP Audit Events --

    pub fn insert_dlp_audit_event(&self, event: &DlpAuditEvent) -> CoreResult<i64> {
        self.with_immediate_tx(|tx| tx.insert_dlp_audit_event(event))
    }

    pub fn list_dlp_audit_events(&self, session_id: SessionId) -> CoreResult<Vec<DlpAuditEvent>> {
        self.with_read_connection(|conn| DbTx::new(conn).list_dlp_audit_events(session_id))
    }

    pub fn sum_dlp_redactions_by_session(&self) -> CoreResult<HashMap<SessionId, u64>> {
        self.with_read_connection(|conn| DbTx::new(conn).sum_dlp_redactions_by_session())
    }

    // -- Vault Keys --

    pub fn upsert_vault_key(&self, key: &VaultKeyMeta) -> CoreResult<()> {
        self.with_immediate_tx(|tx| tx.upsert_vault_key(key))
    }

    pub fn get_vault_key(&self, key_id: &str) -> CoreResult<Option<VaultKeyMeta>> {
        self.with_read_connection(|conn| DbTx::new(conn).get_vault_key(key_id))
    }

    pub fn list_vault_keys(&self) -> CoreResult<Vec<VaultKeyMeta>> {
        self.with_read_connection(|conn| DbTx::new(conn).list_vault_keys())
    }

    // -- Full-Text Search (FTS5 Trigram + LIKE fallback) --

    pub fn search_sessions_and_turns(
        &self,
        query: &str,
        limit: usize,
    ) -> CoreResult<SearchResults> {
        self.with_read_connection(|conn| DbTx::new(conn).search_sessions_and_turns(query, limit))
    }
}

// ---------------------------------------------------------------------------
// Transactional Database Operations Handle (DbTx)
// ---------------------------------------------------------------------------

/// Scoped database operations bound to an active [`Connection`] or SQLite `IMMEDIATE` transaction.
pub struct DbTx<'a> {
    conn: &'a Connection,
}

impl<'a> DbTx<'a> {
    pub fn new(conn: &'a Connection) -> Self {
        Self { conn }
    }

    pub fn raw_conn(&self) -> &'a Connection {
        self.conn
    }

    pub fn schema_version(&self) -> CoreResult<u32> {
        let version: u32 = self.conn.query_row(
            "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
            [],
            |row| row.get(0),
        )?;
        Ok(version)
    }

    // -----------------------------------------------------------------------
    // 1. Projects (HLC-LWW name, OR-Set union harnesses_json)
    // -----------------------------------------------------------------------

    pub fn upsert_project(&self, incoming: &Project) -> CoreResult<Project> {
        let merged = if let Some(existing) = self.get_project(&incoming.project_id)? {
            let (name, name_hlc) = if incoming.name_hlc > existing.name_hlc {
                (incoming.name.clone(), incoming.name_hlc)
            } else {
                (existing.name, existing.name_hlc)
            };

            let mut harness_set: BTreeSet<HarnessId> = existing.harnesses.into_iter().collect();
            harness_set.extend(incoming.harnesses.iter().copied());
            let harnesses: Vec<HarnessId> = harness_set.into_iter().collect();

            let git_root_commit = incoming.git_root_commit.clone().or(existing.git_root_commit);
            let git_remote_url = incoming.git_remote_url.clone().or(existing.git_remote_url);
            let kind = if existing.kind == ProjectKind::Git {
                ProjectKind::Git
            } else {
                incoming.kind
            };
            let created_at = if existing.created_at <= incoming.created_at {
                existing.created_at
            } else {
                incoming.created_at.clone()
            };
            let updated_hlc = existing.updated_hlc.max(incoming.updated_hlc);

            Project {
                project_id: incoming.project_id.clone(),
                org_id: existing.org_id,
                name,
                name_hlc,
                kind,
                git_root_commit,
                git_remote_url,
                harnesses,
                created_at,
                updated_hlc,
            }
        } else {
            let mut harness_set: BTreeSet<HarnessId> = incoming.harnesses.iter().copied().collect();
            let harnesses: Vec<HarnessId> = harness_set.drain_to_vec();
            Project {
                harnesses,
                ..incoming.clone()
            }
        };

        let harnesses_json = serde_json::to_string(&merged.harnesses)?;
        self.conn.execute(
            "INSERT INTO projects (
                project_id, org_id, name, name_hlc, kind, git_root_commit,
                git_remote_url, harnesses_json, created_at, updated_hlc
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(project_id) DO UPDATE SET
                org_id = excluded.org_id,
                name = excluded.name,
                name_hlc = excluded.name_hlc,
                kind = excluded.kind,
                git_root_commit = excluded.git_root_commit,
                git_remote_url = excluded.git_remote_url,
                harnesses_json = excluded.harnesses_json,
                created_at = excluded.created_at,
                updated_hlc = excluded.updated_hlc",
            params![
                merged.project_id.as_str(),
                merged.org_id.as_str(),
                merged.name,
                merged.name_hlc.encode(),
                merged.kind.as_str(),
                merged.git_root_commit,
                merged.git_remote_url,
                harnesses_json,
                merged.created_at,
                merged.updated_hlc.encode(),
            ],
        )?;

        Ok(merged)
    }

    pub fn get_project(&self, project_id: &ProjectId) -> CoreResult<Option<Project>> {
        self.conn
            .query_row(
                "SELECT project_id, org_id, name, name_hlc, kind, git_root_commit,
                        git_remote_url, harnesses_json, created_at, updated_hlc
                 FROM projects
                 WHERE project_id = ?1",
                params![project_id.as_str()],
                row_to_project,
            )
            .optional()
            .map_err(CoreError::from)
    }

    pub fn list_projects(&self, org_id: Option<&OrgId>) -> CoreResult<Vec<Project>> {
        let mut out = Vec::new();
        if let Some(org) = org_id {
            let mut stmt = self.conn.prepare(
                "SELECT project_id, org_id, name, name_hlc, kind, git_root_commit,
                        git_remote_url, harnesses_json, created_at, updated_hlc
                 FROM projects
                 WHERE org_id = ?1
                 ORDER BY updated_hlc DESC",
            )?;
            let rows = stmt.query_map(params![org.as_str()], row_to_project)?;
            for row in rows {
                out.push(row?);
            }
        } else {
            let mut stmt = self.conn.prepare(
                "SELECT project_id, org_id, name, name_hlc, kind, git_root_commit,
                        git_remote_url, harnesses_json, created_at, updated_hlc
                 FROM projects
                 ORDER BY updated_hlc DESC",
            )?;
            let rows = stmt.query_map([], row_to_project)?;
            for row in rows {
                out.push(row?);
            }
        }
        Ok(out)
    }

    // -----------------------------------------------------------------------
    // 2. Sessions (HLC-LWW per mutable field + O(log N) FTS5 rowid maintenance)
    // -----------------------------------------------------------------------

    pub fn upsert_session(&self, incoming: &Session) -> CoreResult<Session> {
        let existing_opt = self.get_session(incoming.session_id)?;
        let (merged, fts_needs_update, is_insert) = if let Some(existing) = existing_opt {
            let (title, display_slug, title_hlc, title_changed) =
                if incoming.title_hlc > existing.title_hlc {
                    let changed = incoming.title != existing.title
                        || incoming.display_slug != existing.display_slug;
                    (
                        incoming.title.clone(),
                        incoming.display_slug.clone(),
                        incoming.title_hlc,
                        changed,
                    )
                } else {
                    (existing.title, existing.display_slug, existing.title_hlc, false)
                };

            let (visibility, visibility_hlc) = if incoming.visibility_hlc > existing.visibility_hlc {
                (incoming.visibility, incoming.visibility_hlc)
            } else {
                (existing.visibility, existing.visibility_hlc)
            };

            let (archived, archived_hlc) = if incoming.archived_hlc > existing.archived_hlc {
                (incoming.archived, incoming.archived_hlc)
            } else {
                (existing.archived, existing.archived_hlc)
            };

            let created_at = if existing.created_at <= incoming.created_at {
                existing.created_at
            } else {
                incoming.created_at.clone()
            };
            let updated_hlc = existing.updated_hlc.max(incoming.updated_hlc);

            (
                Session {
                    session_id: existing.session_id,
                    org_id: existing.org_id,
                    project_id: existing.project_id,
                    display_slug,
                    title,
                    title_hlc,
                    origin_harness: existing.origin_harness,
                    origin_conversation_id: existing
                        .origin_conversation_id
                        .or_else(|| incoming.origin_conversation_id.clone()),
                    origin_device_id: existing.origin_device_id,
                    visibility,
                    visibility_hlc,
                    archived,
                    archived_hlc,
                    created_at,
                    updated_hlc,
                },
                title_changed,
                false,
            )
        } else {
            (incoming.clone(), true, true)
        };

        let session_id_str = merged.session_id.to_string();
        if is_insert {
            self.conn.execute(
                "INSERT INTO sessions (
                    session_id, org_id, project_id, display_slug, title, title_hlc,
                    origin_harness, origin_conversation_id, origin_device_id,
                    visibility, visibility_hlc, archived, archived_hlc, created_at, updated_hlc
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
                params![
                    session_id_str,
                    merged.org_id.as_str(),
                    merged.project_id.as_str(),
                    merged.display_slug,
                    merged.title,
                    merged.title_hlc.encode(),
                    merged.origin_harness.as_str(),
                    merged.origin_conversation_id,
                    merged.origin_device_id,
                    merged.visibility.as_str(),
                    merged.visibility_hlc.encode(),
                    bool_to_int(merged.archived),
                    merged.archived_hlc.encode(),
                    merged.created_at,
                    merged.updated_hlc.encode(),
                ],
            )?;
            let rowid = self.conn.last_insert_rowid();
            // Pad indexed FTS5 text with two trailing spaces so 1-2 char substrings at the very
            // end of a title/slug still generate a trigram token for indexed short-query lookups.
            let fts_title = format!("{}  ", merged.title);
            let fts_slug = format!("{}  ", merged.display_slug);
            self.conn.execute(
                "INSERT INTO fts_sessions(rowid, session_id, title, display_slug)
                 VALUES (?1, ?2, ?3, ?4)",
                params![rowid, session_id_str, fts_title, fts_slug],
            )?;
        } else {
            self.conn.execute(
                "UPDATE sessions SET
                    display_slug = ?2,
                    title = ?3,
                    title_hlc = ?4,
                    origin_conversation_id = ?5,
                    visibility = ?6,
                    visibility_hlc = ?7,
                    archived = ?8,
                    archived_hlc = ?9,
                    created_at = ?10,
                    updated_hlc = ?11
                 WHERE session_id = ?1",
                params![
                    session_id_str,
                    merged.display_slug,
                    merged.title,
                    merged.title_hlc.encode(),
                    merged.origin_conversation_id,
                    merged.visibility.as_str(),
                    merged.visibility_hlc.encode(),
                    bool_to_int(merged.archived),
                    merged.archived_hlc.encode(),
                    merged.created_at,
                    merged.updated_hlc.encode(),
                ],
            )?;

            if fts_needs_update {
                let rowid: i64 = self.conn.query_row(
                    "SELECT rowid FROM sessions WHERE session_id = ?1",
                    params![session_id_str],
                    |r| r.get(0),
                )?;
                self.conn
                    .execute("DELETE FROM fts_sessions WHERE rowid = ?1", params![rowid])?;
                let fts_title = format!("{}  ", merged.title);
                let fts_slug = format!("{}  ", merged.display_slug);
                self.conn.execute(
                    "INSERT INTO fts_sessions(rowid, session_id, title, display_slug)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![rowid, session_id_str, fts_title, fts_slug],
                )?;
            }
        }

        Ok(merged)
    }

    /// Touches `sessions.updated_hlc = MAX(updated_hlc, hlc)` when a child head advances.
    pub fn touch_session_updated_hlc(&self, session_id: SessionId, hlc: Hlc) -> CoreResult<()> {
        let encoded = hlc.encode();
        self.conn.execute(
            "UPDATE sessions
             SET updated_hlc = CASE WHEN updated_hlc < ?2 THEN ?2 ELSE updated_hlc END
             WHERE session_id = ?1",
            params![session_id.to_string(), encoded],
        )?;
        Ok(())
    }

    pub fn get_session(&self, session_id: SessionId) -> CoreResult<Option<Session>> {
        self.conn
            .query_row(
                "SELECT session_id, org_id, project_id, display_slug, title, title_hlc,
                        origin_harness, origin_conversation_id, origin_device_id,
                        visibility, visibility_hlc, archived, archived_hlc, created_at, updated_hlc
                 FROM sessions
                 WHERE session_id = ?1",
                params![session_id.to_string()],
                row_to_session,
            )
            .optional()
            .map_err(CoreError::from)
    }

    pub fn find_session_by_origin(
        &self,
        project_id: &ProjectId,
        origin_harness: HarnessId,
        origin_conversation_id: &str,
    ) -> CoreResult<Option<Session>> {
        self.conn
            .query_row(
                "SELECT session_id, org_id, project_id, display_slug, title, title_hlc,
                        origin_harness, origin_conversation_id, origin_device_id,
                        visibility, visibility_hlc, archived, archived_hlc, created_at, updated_hlc
                 FROM sessions
                 WHERE project_id = ?1
                   AND origin_harness = ?2
                   AND origin_conversation_id = ?3
                 ORDER BY updated_hlc DESC
                 LIMIT 1",
                params![
                    project_id.as_str(),
                    origin_harness.as_str(),
                    origin_conversation_id
                ],
                row_to_session,
            )
            .optional()
            .map_err(CoreError::from)
    }

    /// Fast paginated session listing backed by `idx_sessions_updated` / `idx_sessions_project_updated`
    /// plus O(1) PK lookups on `session_heads` for the returned page (< 10ms at 100k sessions).
    pub fn list_sessions(&self, filter: &SessionListFilter) -> CoreResult<Vec<SessionListItem>> {
        if filter.limit == 0 {
            return Ok(Vec::new());
        }

        let mut sql = String::from(
            "SELECT s.session_id, s.org_id, s.project_id, s.display_slug, s.title, s.title_hlc,
                    s.origin_harness, s.origin_conversation_id, s.origin_device_id,
                    s.visibility, s.visibility_hlc, s.archived, s.archived_hlc, s.created_at, s.updated_hlc
             FROM sessions s
             WHERE 1=1",
        );
        let mut bound: Vec<rusqlite::types::Value> = Vec::new();

        if let Some(ref project_id) = filter.project_id {
            bound.push(rusqlite::types::Value::Text(project_id.as_str().to_string()));
            sql.push_str(&format!(" AND s.project_id = ?{}", bound.len()));
        }
        if let Some(ref org_id) = filter.org_id {
            bound.push(rusqlite::types::Value::Text(org_id.as_str().to_string()));
            sql.push_str(&format!(" AND s.org_id = ?{}", bound.len()));
        }
        if !filter.include_archived {
            sql.push_str(" AND s.archived = 0");
        }
        if let Some(harness) = filter.harness {
            bound.push(rusqlite::types::Value::Text(harness.as_str().to_string()));
            let idx = bound.len();
            sql.push_str(&format!(
                " AND (s.origin_harness = ?{idx} OR EXISTS (SELECT 1 FROM session_heads h WHERE h.session_id = s.session_id AND h.harness = ?{idx}))"
            ));
        }

        bound.push(rusqlite::types::Value::Integer(filter.limit as i64));
        let lim_idx = bound.len();
        bound.push(rusqlite::types::Value::Integer(filter.offset as i64));
        let off_idx = bound.len();
        sql.push_str(&format!(
            " ORDER BY s.updated_hlc DESC LIMIT ?{lim_idx} OFFSET ?{off_idx}"
        ));

        let mut stmt = self.conn.prepare(&sql)?;
        let sessions: Vec<Session> = stmt
            .query_map(rusqlite::params_from_iter(bound.iter()), row_to_session)?
            .collect::<Result<Vec<_>, _>>()?;

        if sessions.is_empty() {
            return Ok(Vec::new());
        }

        // Fetch head stats strictly for the small page of returned sessions via PK prefix index.
        let mut head_stmt = self.conn.prepare_cached(
            "SELECT harness, status, turn_count, last_turn_at
             FROM session_heads
             WHERE session_id = ?1",
        )?;

        let mut items = Vec::with_capacity(sessions.len());
        for session in sessions {
            let sid = session.session_id.to_string();
            let mut head_count = 0u64;
            let mut active_head_count = 0u64;
            let mut total_turn_count = 0u64;
            let mut harness_set = BTreeSet::new();
            let mut latest_activity_at: Option<String> = None;

            let rows = head_stmt.query_map(params![sid], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, Option<String>>(3)?,
                ))
            })?;

            for row in rows {
                let (h_str, status_str, turn_cnt, last_turn) = row?;
                head_count += 1;
                if status_str == "active" {
                    active_head_count += 1;
                }
                total_turn_count = total_turn_count.saturating_add(turn_cnt.max(0) as u64);
                if let Ok(hid) = HarnessId::from_str(&h_str) {
                    harness_set.insert(hid);
                }
                if let Some(ts) = last_turn {
                    if latest_activity_at.as_ref().is_none_or(|cur| ts > *cur) {
                        latest_activity_at = Some(ts);
                    }
                }
            }

            if harness_set.is_empty() {
                harness_set.insert(session.origin_harness);
            }

            items.push(SessionListItem {
                session,
                head_count,
                active_head_count,
                total_turn_count,
                harnesses: harness_set.into_iter().collect(),
                latest_activity_at,
            });
        }

        Ok(items)
    }

    pub fn count_sessions(&self, project_id: Option<&ProjectId>) -> CoreResult<u64> {
        let count: i64 = if let Some(pid) = project_id {
            self.conn.query_row(
                "SELECT COUNT(*) FROM sessions WHERE project_id = ?1",
                params![pid.as_str()],
                |r| r.get(0),
            )?
        } else {
            self.conn
                .query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))?
        };
        Ok(count.max(0) as u64)
    }

    pub fn count_sessions_by_project(&self) -> CoreResult<HashMap<String, u64>> {
        let mut stmt = self
            .conn
            .prepare("SELECT project_id, COUNT(*) FROM sessions GROUP BY project_id")?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?;
        let mut counts = HashMap::new();
        for row in rows {
            let (project_id, count) = row?;
            counts.insert(project_id, count.max(0) as u64);
        }
        Ok(counts)
    }

    // -----------------------------------------------------------------------
    // 3. Session Heads & Causal DAG Ancestry
    // -----------------------------------------------------------------------

    pub fn upsert_head(&self, head: &SessionHead) -> CoreResult<SessionHead> {
        let (forked_from_head_id, forked_from_turn_hash, fork_reason) =
            if let Some(ref origin) = head.forked_from {
                (
                    Some(origin.head_id.as_str().to_string()),
                    origin.turn_hash.as_ref().map(|h| h.as_str().to_string()),
                    Some(origin.reason.as_str().to_string()),
                )
            } else {
                (None, None, None)
            };

        self.conn.execute(
            "INSERT INTO session_heads (
                session_id, head_id, owner_device_id, owner_actor_id, harness,
                source_conversation_id, head_snapshot_hash, tip_turn_hash,
                forked_from_head_id, forked_from_turn_hash, fork_reason, status,
                turn_count, artifact_count, has_native_mirror, native_mirror_hydrated,
                native_mirror_redacted, last_turn_at, updated_hlc
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19
             )
             ON CONFLICT(session_id, head_id) DO UPDATE SET
                owner_device_id = excluded.owner_device_id,
                owner_actor_id = COALESCE(excluded.owner_actor_id, session_heads.owner_actor_id),
                harness = excluded.harness,
                source_conversation_id = COALESCE(excluded.source_conversation_id, session_heads.source_conversation_id),
                head_snapshot_hash = COALESCE(excluded.head_snapshot_hash, session_heads.head_snapshot_hash),
                tip_turn_hash = COALESCE(excluded.tip_turn_hash, session_heads.tip_turn_hash),
                forked_from_head_id = COALESCE(excluded.forked_from_head_id, session_heads.forked_from_head_id),
                forked_from_turn_hash = COALESCE(excluded.forked_from_turn_hash, session_heads.forked_from_turn_hash),
                fork_reason = COALESCE(excluded.fork_reason, session_heads.fork_reason),
                status = excluded.status,
                turn_count = excluded.turn_count,
                artifact_count = excluded.artifact_count,
                has_native_mirror = excluded.has_native_mirror,
                native_mirror_hydrated = excluded.native_mirror_hydrated,
                native_mirror_redacted = excluded.native_mirror_redacted,
                last_turn_at = COALESCE(excluded.last_turn_at, session_heads.last_turn_at),
                updated_hlc = CASE
                    WHEN excluded.updated_hlc > session_heads.updated_hlc THEN excluded.updated_hlc
                    ELSE session_heads.updated_hlc
                END",
            params![
                head.session_id.to_string(),
                head.head_id.as_str(),
                head.owner_device_id,
                head.owner_actor_id,
                head.harness.as_str(),
                head.source_conversation_id,
                head.head_snapshot_hash.as_ref().map(|h| h.as_str()),
                head.tip_turn_hash.as_ref().map(|h| h.as_str()),
                forked_from_head_id,
                forked_from_turn_hash,
                fork_reason,
                head.status.as_str(),
                head.turn_count as i64,
                head.artifact_count as i64,
                bool_to_int(head.has_native_mirror),
                bool_to_int(head.native_mirror_hydrated),
                bool_to_int(head.native_mirror_redacted),
                head.last_turn_at,
                head.updated_hlc.encode(),
            ],
        )?;

        self.touch_session_updated_hlc(head.session_id, head.updated_hlc)?;
        self.get_head(head.session_id, &head.head_id)?
            .ok_or_else(|| CoreError::Database("failed to read back upserted head".to_string()))
    }

    /// Updates a head's status (e.g. marking source heads `Synthesized` or `Archived`).
    pub fn set_head_status(
        &self,
        session_id: SessionId,
        head_id: &HeadId,
        status: HeadStatus,
        hlc: Hlc,
    ) -> CoreResult<bool> {
        let changed = self.conn.execute(
            "UPDATE session_heads
             SET status = ?3,
                 updated_hlc = CASE WHEN updated_hlc < ?4 THEN ?4 ELSE updated_hlc END
             WHERE session_id = ?1 AND head_id = ?2",
            params![
                session_id.to_string(),
                head_id.as_str(),
                status.as_str(),
                hlc.encode(),
            ],
        )?;
        Ok(changed > 0)
    }

    pub fn get_head(
        &self,
        session_id: SessionId,
        head_id: &HeadId,
    ) -> CoreResult<Option<SessionHead>> {
        self.conn
            .query_row(
                "SELECT session_id, head_id, owner_device_id, owner_actor_id, harness,
                        source_conversation_id, head_snapshot_hash, tip_turn_hash,
                        forked_from_head_id, forked_from_turn_hash, fork_reason, status,
                        turn_count, artifact_count, has_native_mirror, native_mirror_hydrated,
                        native_mirror_redacted, last_turn_at, updated_hlc
                 FROM session_heads
                 WHERE session_id = ?1 AND head_id = ?2",
                params![session_id.to_string(), head_id.as_str()],
                row_to_head,
            )
            .optional()
            .map_err(CoreError::from)
    }

    pub fn list_heads(&self, session_id: SessionId) -> CoreResult<Vec<SessionHead>> {
        let mut stmt = self.conn.prepare(
            "SELECT session_id, head_id, owner_device_id, owner_actor_id, harness,
                    source_conversation_id, head_snapshot_hash, tip_turn_hash,
                    forked_from_head_id, forked_from_turn_hash, fork_reason, status,
                    turn_count, artifact_count, has_native_mirror, native_mirror_hydrated,
                    native_mirror_redacted, last_turn_at, updated_hlc
             FROM session_heads
             WHERE session_id = ?1
             ORDER BY updated_hlc DESC, head_id ASC",
        )?;
        let rows = stmt.query_map(params![session_id.to_string()], row_to_head)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn list_all_heads_grouped(&self) -> CoreResult<HashMap<SessionId, Vec<SessionHead>>> {
        let mut stmt = self.conn.prepare(
            "SELECT session_id, head_id, owner_device_id, owner_actor_id, harness,
                    source_conversation_id, head_snapshot_hash, tip_turn_hash,
                    forked_from_head_id, forked_from_turn_hash, fork_reason, status,
                    turn_count, artifact_count, has_native_mirror, native_mirror_hydrated,
                    native_mirror_redacted, last_turn_at, updated_hlc
             FROM session_heads
             ORDER BY updated_hlc DESC, head_id ASC",
        )?;
        let rows = stmt.query_map([], row_to_head)?;
        let mut grouped: HashMap<SessionId, Vec<SessionHead>> = HashMap::new();
        for row in rows {
            let head = row?;
            grouped.entry(head.session_id).or_default().push(head);
        }
        Ok(grouped)
    }

    /// Finds heads matching `(project_id, harness, source_conversation_id)` ordered by `updated_hlc DESC`.
    pub fn find_heads_by_project_and_conversation(
        &self,
        project_id: &ProjectId,
        harness: HarnessId,
        source_conversation_id: &str,
    ) -> CoreResult<Vec<SessionHead>> {
        let mut stmt = self.conn.prepare(
            "SELECT h.session_id, h.head_id, h.owner_device_id, h.owner_actor_id, h.harness,
                    h.source_conversation_id, h.head_snapshot_hash, h.tip_turn_hash,
                    h.forked_from_head_id, h.forked_from_turn_hash, h.fork_reason, h.status,
                    h.turn_count, h.artifact_count, h.has_native_mirror, h.native_mirror_hydrated,
                    h.native_mirror_redacted, h.last_turn_at, h.updated_hlc
             FROM session_heads h
             JOIN sessions s ON s.session_id = h.session_id
             WHERE s.project_id = ?1
               AND h.harness = ?2
               AND h.source_conversation_id = ?3
             ORDER BY h.updated_hlc DESC, h.head_id ASC",
        )?;
        let rows = stmt.query_map(
            params![
                project_id.as_str(),
                harness.as_str(),
                source_conversation_id
            ],
            row_to_head,
        )?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Fast index-backed lookup using `idx_heads_device_harness_conv`.
    pub fn find_head_for_device_conversation(
        &self,
        owner_device_id: &str,
        harness: HarnessId,
        source_conversation_id: &str,
    ) -> CoreResult<Option<SessionHead>> {
        self.conn
            .query_row(
                "SELECT session_id, head_id, owner_device_id, owner_actor_id, harness,
                        source_conversation_id, head_snapshot_hash, tip_turn_hash,
                        forked_from_head_id, forked_from_turn_hash, fork_reason, status,
                        turn_count, artifact_count, has_native_mirror, native_mirror_hydrated,
                        native_mirror_redacted, last_turn_at, updated_hlc
                 FROM session_heads
                 WHERE owner_device_id = ?1
                   AND harness = ?2
                   AND source_conversation_id = ?3
                 ORDER BY updated_hlc DESC
                 LIMIT 1",
                params![owner_device_id, harness.as_str(), source_conversation_id],
                row_to_head,
            )
            .optional()
            .map_err(CoreError::from)
    }

    /// Walks `turn_parents` strictly backwards from `head.tip_turn_hash` and returns the full
    /// causal ancestry of this head in topological order (ancestors before descendants), NEVER
    /// including turns belonging exclusively to sibling heads.
    pub fn get_head_turn_chain(
        &self,
        session_id: SessionId,
        head_id: &HeadId,
    ) -> CoreResult<Vec<TurnObject>> {
        let Some(head) = self.get_head(session_id, head_id)? else {
            return Err(CoreError::NotFound {
                entity: "SessionHead",
                id: format!("{session_id}/{head_id}"),
            });
        };
        let Some(tip) = head.tip_turn_hash else {
            return Ok(Vec::new());
        };
        self.get_turn_ancestry_from_tip(&tip)
    }

    /// Walks `turn_parents` backwards starting from `tip_turn_hash` and returns all reachable
    /// persisted turns in deterministic topological order (parents before children).
    pub fn get_turn_ancestry_from_tip(
        &self,
        tip_turn_hash: &ContentHash,
    ) -> CoreResult<Vec<TurnObject>> {
        let mut visited: HashSet<ContentHash> = HashSet::new();
        let mut queue: VecDeque<ContentHash> = VecDeque::new();
        let mut nodes: HashMap<ContentHash, TurnObject> = HashMap::new();

        visited.insert(tip_turn_hash.clone());
        queue.push_back(tip_turn_hash.clone());

        while let Some(hash) = queue.pop_front() {
            if let Some(turn) = self.get_turn(&hash)? {
                for parent in &turn.parent_turn_ids {
                    if visited.insert(parent.clone()) {
                        queue.push_back(parent.clone());
                    }
                }
                nodes.insert(hash, turn);
            }
        }

        if nodes.is_empty() {
            return Ok(Vec::new());
        }

        // Kahn's topological sort with deterministic tie-breaking by (seq_hint, hlc, turn_hash).
        let mut indegree: HashMap<ContentHash, usize> = HashMap::with_capacity(nodes.len());
        let mut children: HashMap<ContentHash, Vec<ContentHash>> = HashMap::with_capacity(nodes.len());

        for (hash, turn) in &nodes {
            let mut deg = 0usize;
            for parent in &turn.parent_turn_ids {
                if nodes.contains_key(parent) {
                    deg += 1;
                    children
                        .entry(parent.clone())
                        .or_default()
                        .push(hash.clone());
                }
            }
            indegree.insert(hash.clone(), deg);
        }

        let mut ready: BinaryHeap<Reverse<(u64, Hlc, ContentHash)>> = BinaryHeap::new();
        for (hash, &deg) in &indegree {
            if deg == 0 {
                let turn = &nodes[hash];
                ready.push(Reverse((turn.seq_hint, turn.hlc, hash.clone())));
            }
        }

        let mut ordered = Vec::with_capacity(nodes.len());
        while let Some(Reverse((_, _, hash))) = ready.pop() {
            if let Some(turn) = nodes.get(&hash) {
                ordered.push(turn.clone());
            }
            if let Some(kids) = children.get(&hash) {
                for kid in kids {
                    if let Some(deg) = indegree.get_mut(kid) {
                        *deg -= 1;
                        if *deg == 0 {
                            let kid_turn = &nodes[kid];
                            ready.push(Reverse((kid_turn.seq_hint, kid_turn.hlc, kid.clone())));
                        }
                    }
                }
            }
        }

        // Defensive fallback if any unexpected cycle ever appeared in corrupt data.
        if ordered.len() < nodes.len() {
            let emitted: HashSet<ContentHash> =
                ordered.iter().map(|t| t.turn_hash.clone()).collect();
            let mut rest: Vec<TurnObject> = nodes
                .into_values()
                .filter(|t| !emitted.contains(&t.turn_hash))
                .collect();
            rest.sort_by(|a, b| {
                a.seq_hint
                    .cmp(&b.seq_hint)
                    .then_with(|| a.hlc.cmp(&b.hlc))
                    .then_with(|| a.turn_hash.cmp(&b.turn_hash))
            });
            ordered.extend(rest);
        }

        Ok(ordered)
    }

    /// Lightweight causal ancestry walk returning only `(turn_hash, (source_harness, step_index))`
    /// along THIS head's `tip_turn_hash -> turn_parents` ancestry (never crossing sibling heads).
    pub fn get_head_ancestor_step_set(
        &self,
        session_id: SessionId,
        head_id: &HeadId,
    ) -> CoreResult<HeadAncestorSet> {
        let Some(head) = self.get_head(session_id, head_id)? else {
            return Err(CoreError::NotFound {
                entity: "SessionHead",
                id: format!("{session_id}/{head_id}"),
            });
        };

        let Some(tip) = head.tip_turn_hash else {
            return Ok(HeadAncestorSet::default());
        };

        let mut visited: HashSet<ContentHash> = HashSet::new();
        let mut queue: VecDeque<ContentHash> = VecDeque::new();
        let mut turn_hashes: HashSet<ContentHash> = HashSet::new();
        let mut harness_step_indices: HashSet<(HarnessId, u64)> = HashSet::new();
        let mut chain_len = 0u64;

        let mut meta_stmt = self.conn.prepare_cached(
            "SELECT source_harness, step_index FROM turns WHERE turn_hash = ?1",
        )?;
        let mut parent_stmt = self.conn.prepare_cached(
            "SELECT parent_turn_hash FROM turn_parents WHERE turn_hash = ?1 ORDER BY ordinal ASC",
        )?;

        visited.insert(tip.clone());
        queue.push_back(tip.clone());

        while let Some(hash) = queue.pop_front() {
            let meta_opt: Option<(String, Option<i64>)> = meta_stmt
                .query_row(params![hash.as_str()], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?;

            if let Some((harness_str, step_opt)) = meta_opt {
                chain_len += 1;
                turn_hashes.insert(hash.clone());
                if let (Ok(hid), Some(step)) = (HarnessId::from_str(&harness_str), step_opt) {
                    if step >= 0 {
                        harness_step_indices.insert((hid, step as u64));
                    }
                }

                let parents = parent_stmt.query_map(params![hash.as_str()], |r| {
                    r.get::<_, String>(0)
                })?;
                for p_res in parents {
                    let p_str = p_res?;
                    if let Ok(parent_hash) = ContentHash::parse(&p_str) {
                        if visited.insert(parent_hash.clone()) {
                            queue.push_back(parent_hash);
                        }
                    }
                }
            }
        }

        Ok(HeadAncestorSet {
            tip_turn_hash: Some(tip),
            turn_hashes,
            harness_step_indices,
            chain_len,
        })
    }

    // -----------------------------------------------------------------------
    // 4. Local Head Bindings (local-only routing)
    // -----------------------------------------------------------------------

    pub fn find_binding(
        &self,
        harness: HarnessId,
        source_conversation_id: &str,
    ) -> CoreResult<Option<LocalHeadBinding>> {
        self.conn
            .query_row(
                "SELECT harness, source_conversation_id, session_id, head_id,
                        bound_project_id, last_ingested_mtime_ms, last_ingested_turn_cnt, bound_at
                 FROM local_head_bindings
                 WHERE harness = ?1 AND source_conversation_id = ?2",
                params![harness.as_str(), source_conversation_id],
                row_to_binding,
            )
            .optional()
            .map_err(CoreError::from)
    }

    pub fn upsert_binding(&self, binding: &LocalHeadBinding) -> CoreResult<()> {
        self.conn.execute(
            "INSERT INTO local_head_bindings (
                harness, source_conversation_id, session_id, head_id,
                bound_project_id, last_ingested_mtime_ms, last_ingested_turn_cnt, bound_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(harness, source_conversation_id) DO UPDATE SET
                session_id = excluded.session_id,
                head_id = excluded.head_id,
                bound_project_id = excluded.bound_project_id,
                last_ingested_mtime_ms = COALESCE(excluded.last_ingested_mtime_ms, local_head_bindings.last_ingested_mtime_ms),
                last_ingested_turn_cnt = excluded.last_ingested_turn_cnt,
                bound_at = excluded.bound_at",
            params![
                binding.harness.as_str(),
                binding.source_conversation_id,
                binding.session_id.to_string(),
                binding.head_id.as_str(),
                binding.bound_project_id.as_str(),
                binding.last_ingested_mtime_ms,
                binding.last_ingested_turn_cnt as i64,
                binding.bound_at,
            ],
        )?;
        Ok(())
    }

    pub fn delete_binding(
        &self,
        harness: HarnessId,
        source_conversation_id: &str,
    ) -> CoreResult<bool> {
        let deleted = self.conn.execute(
            "DELETE FROM local_head_bindings WHERE harness = ?1 AND source_conversation_id = ?2",
            params![harness.as_str(), source_conversation_id],
        )?;
        Ok(deleted > 0)
    }

    pub fn list_bindings_for_session(
        &self,
        session_id: SessionId,
    ) -> CoreResult<Vec<LocalHeadBinding>> {
        let mut stmt = self.conn.prepare(
            "SELECT harness, source_conversation_id, session_id, head_id,
                    bound_project_id, last_ingested_mtime_ms, last_ingested_turn_cnt, bound_at
             FROM local_head_bindings
             WHERE session_id = ?1
             ORDER BY bound_at ASC",
        )?;
        let rows = stmt.query_map(params![session_id.to_string()], row_to_binding)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn list_all_bindings_map(
        &self,
    ) -> CoreResult<HashMap<(HarnessId, String), LocalHeadBinding>> {
        let mut stmt = self.conn.prepare(
            "SELECT harness, source_conversation_id, session_id, head_id,
                    bound_project_id, last_ingested_mtime_ms, last_ingested_turn_cnt, bound_at
             FROM local_head_bindings",
        )?;
        let rows = stmt.query_map([], row_to_binding)?;
        let mut map = HashMap::new();
        for r in rows {
            let binding = r?;
            map.insert(
                (binding.harness, binding.source_conversation_id.clone()),
                binding,
            );
        }
        Ok(map)
    }

    // -----------------------------------------------------------------------
    // 5. Turns & Turn Parents (+ FTS5 indexing)
    // -----------------------------------------------------------------------

    /// Idempotently inserts a [`TurnObject`], its `turn_parents` edges, and its `fts_turns` entry.
    /// Returns `Ok(true)` if the turn was newly inserted, `Ok(false)` if `turn_hash` already existed.
    pub fn insert_turn(&self, turn: &TurnObject) -> CoreResult<bool> {
        let preview = turn.content_preview();
        let content_bytes = turn.content.len() as i64;
        let (commit_sha, branch, pr_url) = match &turn.code_provenance {
            Some(p) => (p.commit_sha.as_deref(), p.branch.as_deref(), p.pr_url.as_deref()),
            None => (None, None, None),
        };
        let (in_tok, out_tok, cache_tok) = match &turn.usage {
            Some(u) => (
                u.input_tokens.map(|v| v as i64),
                u.output_tokens.map(|v| v as i64),
                u.cache_read_tokens.map(|v| v as i64),
            ),
            None => (None, None, None),
        };

        let inserted = self.conn.execute(
            "INSERT OR IGNORE INTO turns (
                turn_hash, session_id, seq_hint, step_index, role, turn_type,
                source_harness, source_device, model, status,
                code_commit_sha, code_branch, pr_url,
                input_tokens, output_tokens, cache_read_tokens,
                content_preview, content_text, content_bytes, pack_hash, dlp_redactions, created_at, hlc
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23
             )",
            params![
                turn.turn_hash.as_str(),
                turn.session_id.to_string(),
                turn.seq_hint as i64,
                turn.step_index.map(|v| v as i64),
                turn.role.as_str(),
                turn.turn_type.as_str(),
                turn.source_harness.as_str(),
                turn.source_device,
                turn.model,
                turn.status.as_str(),
                commit_sha,
                branch,
                pr_url,
                in_tok,
                out_tok,
                cache_tok,
                preview,
                turn.content,
                content_bytes,
                turn.pack_hash.as_ref().map(|h| h.as_str()),
                turn.dlp_redactions as i64,
                turn.created_at,
                turn.hlc.encode(),
            ],
        )?;

        if inserted > 0 {
            let rowid = self.conn.last_insert_rowid();
            let fts_content = format_fts_turn_content(turn.turn_type, &turn.content);
            self.conn.execute(
                "INSERT INTO fts_turns(rowid, turn_hash, session_id, content_text)
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    rowid,
                    turn.turn_hash.as_str(),
                    turn.session_id.to_string(),
                    fts_content,
                ],
            )?;
        } else {
            if let Some(ref pack_hash) = turn.pack_hash {
                // Backfill pack_hash if turn previously existed unpacked.
                self.conn.execute(
                    "UPDATE turns SET pack_hash = ?2 WHERE turn_hash = ?1 AND pack_hash IS NULL",
                    params![turn.turn_hash.as_str(), pack_hash.as_str()],
                )?;
            }

            // Upgrade previously unhydrated turn content (containing `<<HUMA_BLOB:` placeholders)
            // when a subsequent replay supplies rehydrated full UTF-8 text.
            if !turn.content.contains(crate::disagg::TURN_BLOB_TOKEN_PREFIX) {
                let existing_meta: Option<(i64, Option<String>)> = self
                    .conn
                    .query_row(
                        "SELECT rowid, content_text FROM turns WHERE turn_hash = ?1",
                        params![turn.turn_hash.as_str()],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                if let Some((rowid, Some(existing_text))) = existing_meta {
                    if existing_text.contains(crate::disagg::TURN_BLOB_TOKEN_PREFIX) {
                        self.conn.execute(
                            "UPDATE turns SET content_preview = ?2, content_text = ?3, content_bytes = ?4 WHERE turn_hash = ?1",
                            params![turn.turn_hash.as_str(), preview, turn.content, content_bytes],
                        )?;
                        let fts_content = format_fts_turn_content(turn.turn_type, &turn.content);
                        self.conn.execute(
                            "DELETE FROM fts_turns WHERE rowid = ?1",
                            params![rowid],
                        )?;
                        self.conn.execute(
                            "INSERT INTO fts_turns(rowid, turn_hash, session_id, content_text)
                             VALUES (?1, ?2, ?3, ?4)",
                            params![
                                rowid,
                                turn.turn_hash.as_str(),
                                turn.session_id.to_string(),
                                fts_content,
                            ],
                        )?;
                    }
                }
            }
        }

        // Always ensure parent edges exist idempotently.
        if !turn.parent_turn_ids.is_empty() {
            let mut edge_stmt = self.conn.prepare_cached(
                "INSERT OR IGNORE INTO turn_parents(turn_hash, parent_turn_hash, ordinal)
                 VALUES (?1, ?2, ?3)",
            )?;
            for (ordinal, parent_hash) in turn.parent_turn_ids.iter().enumerate() {
                edge_stmt.execute(params![
                    turn.turn_hash.as_str(),
                    parent_hash.as_str(),
                    ordinal as i64,
                ])?;
            }
        }

        Ok(inserted > 0)
    }

    pub fn update_turn_pack_hash(
        &self,
        turn_hash: &ContentHash,
        pack_hash: &ContentHash,
    ) -> CoreResult<()> {
        self.conn.execute(
            "UPDATE turns SET pack_hash = ?2 WHERE turn_hash = ?1",
            params![turn_hash.as_str(), pack_hash.as_str()],
        )?;
        Ok(())
    }

    pub fn get_turn(&self, turn_hash: &ContentHash) -> CoreResult<Option<TurnObject>> {
        let turn_opt = self
            .conn
            .query_row(
                "SELECT turn_hash, session_id, seq_hint, step_index, role, turn_type,
                        source_harness, source_device, model, status,
                        code_commit_sha, code_branch, pr_url,
                        input_tokens, output_tokens, cache_read_tokens,
                        content_preview, content_text, pack_hash, dlp_redactions, created_at, hlc
                 FROM turns
                 WHERE turn_hash = ?1",
                params![turn_hash.as_str()],
                row_to_turn_without_parents,
            )
            .optional()?;

        let Some(mut turn) = turn_opt else {
            return Ok(None);
        };
        turn.parent_turn_ids = self.get_turn_parents(turn_hash)?;
        Ok(Some(turn))
    }

    pub fn get_turn_parents(&self, turn_hash: &ContentHash) -> CoreResult<Vec<ContentHash>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT parent_turn_hash
             FROM turn_parents
             WHERE turn_hash = ?1
             ORDER BY ordinal ASC",
        )?;
        let rows = stmt.query_map(params![turn_hash.as_str()], |r| r.get::<_, String>(0))?;
        let mut parents = Vec::new();
        for row in rows {
            parents.push(ContentHash::parse(row?)?);
        }
        Ok(parents)
    }

    pub fn list_turns_for_session(&self, session_id: SessionId) -> CoreResult<Vec<TurnObject>> {
        let mut stmt = self.conn.prepare(
            "SELECT turn_hash, session_id, seq_hint, step_index, role, turn_type,
                    source_harness, source_device, model, status,
                    code_commit_sha, code_branch, pr_url,
                    input_tokens, output_tokens, cache_read_tokens,
                    content_preview, content_text, pack_hash, dlp_redactions, created_at, hlc
             FROM turns
             WHERE session_id = ?1
             ORDER BY hlc ASC, seq_hint ASC",
        )?;
        let rows = stmt.query_map(params![session_id.to_string()], row_to_turn_without_parents)?;
        let mut out = Vec::new();
        for row in rows {
            let mut turn = row?;
            turn.parent_turn_ids = self.get_turn_parents(&turn.turn_hash)?;
            out.push(turn);
        }
        Ok(out)
    }

    pub fn list_synthesize_turns_for_session(
        &self,
        session_id: SessionId,
    ) -> CoreResult<Vec<TurnObject>> {
        let mut stmt = self.conn.prepare(
            "SELECT turn_hash, session_id, seq_hint, step_index, role, turn_type,
                    source_harness, source_device, model, status,
                    code_commit_sha, code_branch, pr_url,
                    input_tokens, output_tokens, cache_read_tokens,
                    content_preview, content_text, pack_hash, dlp_redactions, created_at, hlc
             FROM turns
             WHERE session_id = ?1 AND turn_type = 'synthesize'
             ORDER BY hlc ASC, seq_hint ASC",
        )?;
        let rows = stmt.query_map(params![session_id.to_string()], row_to_turn_without_parents)?;
        let mut out = Vec::new();
        for row in rows {
            let mut turn = row?;
            turn.parent_turn_ids = self.get_turn_parents(&turn.turn_hash)?;
            out.push(turn);
        }
        Ok(out)
    }

    // -----------------------------------------------------------------------
    // 6. Snapshots & Snapshot Artifacts
    // -----------------------------------------------------------------------

    pub fn insert_snapshot(&self, snapshot: &SnapshotObject) -> CoreResult<bool> {
        let inserted = self.conn.execute(
            "INSERT OR IGNORE INTO snapshots (
                snapshot_hash, session_id, head_id, parent_snapshot_hash, tip_turn_hash,
                snapshot_kind, checkpoint_name, context_blob_sha256, pack_hash, created_at, hlc
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                snapshot.snapshot_hash.as_str(),
                snapshot.session_id.to_string(),
                snapshot.head_id.as_str(),
                snapshot.parent_snapshot_hash.as_ref().map(|h| h.as_str()),
                snapshot.tip_turn_hash.as_ref().map(|h| h.as_str()),
                snapshot.snapshot_kind.as_str(),
                snapshot.checkpoint_name,
                snapshot.context_blob_sha256.as_ref().map(|h| h.as_str()),
                snapshot.pack_hash.as_ref().map(|h| h.as_str()),
                snapshot.created_at,
                snapshot.hlc.encode(),
            ],
        )?;

        if inserted == 0 {
            if let Some(ref pack_hash) = snapshot.pack_hash {
                self.conn.execute(
                    "UPDATE snapshots SET pack_hash = ?2 WHERE snapshot_hash = ?1 AND pack_hash IS NULL",
                    params![snapshot.snapshot_hash.as_str(), pack_hash.as_str()],
                )?;
            }
        }

        if !snapshot.artifacts.is_empty() {
            let mut art_stmt = self.conn.prepare_cached(
                "INSERT OR IGNORE INTO snapshot_artifacts (
                    snapshot_hash, relative_path, artifact_kind, content_sha256,
                    size_bytes, mime_type, chunk_hashes_json, dlp_status
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            )?;
            for art in &snapshot.artifacts {
                let chunks_json = serde_json::to_string(&art.chunk_hashes)?;
                art_stmt.execute(params![
                    snapshot.snapshot_hash.as_str(),
                    art.relative_path,
                    art.artifact_kind.as_str(),
                    art.content_sha256.as_str(),
                    art.size_bytes as i64,
                    art.mime_type,
                    chunks_json,
                    art.dlp_status.as_str(),
                ])?;
            }
        }

        Ok(inserted > 0)
    }

    pub fn get_snapshot(&self, snapshot_hash: &ContentHash) -> CoreResult<Option<SnapshotObject>> {
        let snap_opt = self
            .conn
            .query_row(
                "SELECT snapshot_hash, session_id, head_id, parent_snapshot_hash, tip_turn_hash,
                        snapshot_kind, checkpoint_name, context_blob_sha256, pack_hash, created_at, hlc
                 FROM snapshots
                 WHERE snapshot_hash = ?1",
                params![snapshot_hash.as_str()],
                row_to_snapshot_without_artifacts,
            )
            .optional()?;

        let Some(mut snap) = snap_opt else {
            return Ok(None);
        };
        snap.artifacts = self.get_snapshot_artifacts(snapshot_hash)?;
        Ok(Some(snap))
    }

    pub fn get_snapshot_artifacts(
        &self,
        snapshot_hash: &ContentHash,
    ) -> CoreResult<Vec<ArtifactEntry>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT relative_path, artifact_kind, content_sha256, size_bytes,
                    mime_type, chunk_hashes_json, dlp_status
             FROM snapshot_artifacts
             WHERE snapshot_hash = ?1
             ORDER BY relative_path ASC",
        )?;
        let rows = stmt.query_map(params![snapshot_hash.as_str()], row_to_artifact_entry)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn list_snapshots_for_head(
        &self,
        session_id: SessionId,
        head_id: &HeadId,
        limit: usize,
    ) -> CoreResult<Vec<SnapshotObject>> {
        let mut stmt = self.conn.prepare(
            "SELECT snapshot_hash, session_id, head_id, parent_snapshot_hash, tip_turn_hash,
                    snapshot_kind, checkpoint_name, context_blob_sha256, pack_hash, created_at, hlc
             FROM snapshots
             WHERE session_id = ?1 AND head_id = ?2
             ORDER BY hlc DESC
             LIMIT ?3",
        )?;
        let rows = stmt.query_map(
            params![session_id.to_string(), head_id.as_str(), limit as i64],
            row_to_snapshot_without_artifacts,
        )?;
        let mut out = Vec::new();
        for row in rows {
            let mut snap = row?;
            snap.artifacts = self.get_snapshot_artifacts(&snap.snapshot_hash)?;
            out.push(snap);
        }
        Ok(out)
    }

    // -----------------------------------------------------------------------
    // 7. Local Chunks & Remote Objects
    // -----------------------------------------------------------------------

    pub fn upsert_local_chunk(&self, chunk: &LocalChunkRecord) -> CoreResult<()> {
        self.conn.execute(
            "INSERT INTO local_chunks (
                chunk_hash, raw_bytes, wire_bytes, cached_locally, last_accessed_at, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(chunk_hash) DO UPDATE SET
                raw_bytes = CASE WHEN excluded.raw_bytes > 0 THEN excluded.raw_bytes ELSE local_chunks.raw_bytes END,
                wire_bytes = CASE WHEN excluded.wire_bytes > 0 THEN excluded.wire_bytes ELSE local_chunks.wire_bytes END,
                cached_locally = MAX(local_chunks.cached_locally, excluded.cached_locally),
                last_accessed_at = CASE
                    WHEN excluded.last_accessed_at > local_chunks.last_accessed_at THEN excluded.last_accessed_at
                    ELSE local_chunks.last_accessed_at
                END",
            params![
                chunk.chunk_hash.as_str(),
                chunk.raw_bytes as i64,
                chunk.wire_bytes as i64,
                bool_to_int(chunk.cached_locally),
                chunk.last_accessed_at,
                chunk.created_at,
            ],
        )?;
        Ok(())
    }

    pub fn get_local_chunk(&self, chunk_hash: &ContentHash) -> CoreResult<Option<LocalChunkRecord>> {
        self.conn
            .query_row(
                "SELECT chunk_hash, raw_bytes, wire_bytes, cached_locally, last_accessed_at, created_at
                 FROM local_chunks
                 WHERE chunk_hash = ?1",
                params![chunk_hash.as_str()],
                |row| {
                    let hash_str: String = row.get(0)?;
                    Ok(LocalChunkRecord {
                        chunk_hash: parse_col_hash(&hash_str, 0)?,
                        raw_bytes: row.get::<_, i64>(1)?.max(0) as u64,
                        wire_bytes: row.get::<_, i64>(2)?.max(0) as u64,
                        cached_locally: row.get::<_, i64>(3)? != 0,
                        last_accessed_at: row.get(4)?,
                        created_at: row.get(5)?,
                    })
                },
            )
            .optional()
            .map_err(CoreError::from)
    }

    pub fn upsert_remote_object(&self, obj: &RemoteObjectRecord) -> CoreResult<()> {
        self.conn.execute(
            "INSERT INTO remote_objects (
                remote_name, object_kind, object_hash, wire_bytes, synced_at,
                packfile_key, pack_offset, pack_length, pack_class
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(remote_name, object_kind, object_hash) DO UPDATE SET
                wire_bytes = excluded.wire_bytes,
                synced_at = excluded.synced_at,
                packfile_key = COALESCE(excluded.packfile_key, remote_objects.packfile_key),
                pack_offset = COALESCE(excluded.pack_offset, remote_objects.pack_offset),
                pack_length = COALESCE(excluded.pack_length, remote_objects.pack_length),
                pack_class = COALESCE(excluded.pack_class, remote_objects.pack_class)",
            params![
                obj.remote_name,
                obj.object_kind,
                obj.object_hash,
                obj.wire_bytes as i64,
                obj.synced_at,
                obj.packfile_key,
                obj.pack_offset.map(|v| v as i64),
                obj.pack_length.map(i64::from),
                obj.pack_class.map(PackClass::as_str),
            ],
        )?;
        Ok(())
    }

    pub fn has_remote_object(
        &self,
        remote_name: &str,
        object_kind: &str,
        object_hash: &str,
    ) -> CoreResult<bool> {
        let found: Option<i64> = self
            .conn
            .query_row(
                "SELECT 1 FROM remote_objects
                 WHERE remote_name = ?1 AND object_kind = ?2 AND object_hash = ?3",
                params![remote_name, object_kind, object_hash],
                |r| r.get(0),
            )
            .optional()?;
        Ok(found.is_some())
    }

    pub fn get_remote_object(
        &self,
        remote_name: &str,
        object_kind: &str,
        object_hash: &str,
    ) -> CoreResult<Option<RemoteObjectRecord>> {
        self.conn
            .query_row(
                "SELECT remote_name, object_kind, object_hash, wire_bytes, synced_at,
                        packfile_key, pack_offset, pack_length, pack_class
                 FROM remote_objects
                 WHERE remote_name = ?1 AND object_kind = ?2 AND object_hash = ?3",
                params![remote_name, object_kind, object_hash],
                row_to_remote_object,
            )
            .optional()
            .map_err(CoreError::from)
    }

    pub fn list_remote_packfiles(
        &self,
        remote_name: &str,
    ) -> CoreResult<Vec<RemotePackfileSummary>> {
        let mut stmt = self.conn.prepare(
            "SELECT remote_name, packfile_key, MAX(pack_class), COUNT(*),
                    COALESCE(SUM(wire_bytes), 0), MAX(synced_at)
             FROM remote_objects
             WHERE remote_name = ?1 AND packfile_key IS NOT NULL
             GROUP BY remote_name, packfile_key
             ORDER BY MAX(synced_at) DESC, packfile_key ASC",
        )?;
        let rows = stmt.query_map(params![remote_name], |row| {
            let class_opt: Option<String> = row.get(2)?;
            let pack_class = class_opt
                .as_deref()
                .map(|s| PackClass::from_str(s).map_err(|e| col_err(2, e)))
                .transpose()?;
            Ok(RemotePackfileSummary {
                remote_name: row.get(0)?,
                packfile_key: row.get(1)?,
                pack_class,
                object_count: row.get::<_, i64>(3)?.max(0) as u64,
                total_wire_bytes: row.get::<_, i64>(4)?.max(0) as u64,
                latest_synced_at: row.get(5)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn list_remote_objects_in_packfile(
        &self,
        remote_name: &str,
        packfile_key: &str,
    ) -> CoreResult<Vec<RemoteObjectRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT remote_name, object_kind, object_hash, wire_bytes, synced_at,
                    packfile_key, pack_offset, pack_length, pack_class
             FROM remote_objects
             WHERE remote_name = ?1 AND packfile_key = ?2
             ORDER BY COALESCE(pack_offset, 0) ASC, object_kind ASC, object_hash ASC",
        )?;
        let rows = stmt.query_map(params![remote_name, packfile_key], row_to_remote_object)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    // -----------------------------------------------------------------------
    // 8. Session Tags (Add-Wins OR-Set)
    // -----------------------------------------------------------------------

    pub fn add_session_tag(&self, session_id: SessionId, tag: &str, hlc: Hlc) -> CoreResult<()> {
        let trimmed = tag.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let encoded = hlc.encode();
        self.conn.execute(
            "INSERT INTO session_tags(session_id, tag, added_hlc, deleted_hlc)
             VALUES (?1, ?2, ?3, NULL)
             ON CONFLICT(session_id, tag) DO UPDATE SET
                added_hlc = CASE
                    WHEN excluded.added_hlc > session_tags.added_hlc THEN excluded.added_hlc
                    ELSE session_tags.added_hlc
                END",
            params![session_id.to_string(), trimmed, encoded],
        )?;
        Ok(())
    }

    pub fn remove_session_tag(
        &self,
        session_id: SessionId,
        tag: &str,
        hlc: Hlc,
    ) -> CoreResult<()> {
        let trimmed = tag.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let encoded = hlc.encode();
        let zero_hlc = Hlc::zero([0u8; 8]).encode();
        self.conn.execute(
            "INSERT INTO session_tags(session_id, tag, added_hlc, deleted_hlc)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(session_id, tag) DO UPDATE SET
                deleted_hlc = CASE
                    WHEN session_tags.deleted_hlc IS NULL OR excluded.deleted_hlc > session_tags.deleted_hlc
                        THEN excluded.deleted_hlc
                    ELSE session_tags.deleted_hlc
                END",
            params![session_id.to_string(), trimmed, zero_hlc, encoded],
        )?;
        Ok(())
    }

    /// Returns active tags where `deleted_hlc IS NULL OR added_hlc >= deleted_hlc` (Add-Wins OR-Set).
    pub fn list_active_session_tags(&self, session_id: SessionId) -> CoreResult<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT tag
             FROM session_tags
             WHERE session_id = ?1
               AND (deleted_hlc IS NULL OR added_hlc >= deleted_hlc)
             ORDER BY tag ASC",
        )?;
        let rows = stmt.query_map(params![session_id.to_string()], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Bulk-reads active tags across all sessions (`deleted_hlc IS NULL OR added_hlc >= deleted_hlc`),
    /// grouped by `session_id`, sorted ascending and deduplicated.
    pub fn list_all_active_tags_grouped(&self) -> CoreResult<HashMap<SessionId, Vec<String>>> {
        let mut stmt = self.conn.prepare(
            "SELECT session_id, tag
             FROM session_tags
             WHERE deleted_hlc IS NULL OR added_hlc >= deleted_hlc
             ORDER BY session_id ASC, tag ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            let sid_str: String = row.get(0)?;
            let tag: String = row.get(1)?;
            Ok((parse_col_session_id(&sid_str, 0)?, tag))
        })?;
        let mut grouped: HashMap<SessionId, Vec<String>> = HashMap::new();
        for row in rows {
            let (session_id, tag) = row?;
            let tags = grouped.entry(session_id).or_default();
            if tags.last().map(String::as_str) != Some(tag.as_str()) {
                tags.push(tag);
            }
        }
        Ok(grouped)
    }

    // -----------------------------------------------------------------------
    // 9. Sync Cursors
    // -----------------------------------------------------------------------

    pub fn upsert_sync_cursor(&self, cursor: &SyncCursorRecord) -> CoreResult<()> {
        self.conn.execute(
            "INSERT INTO sync_cursors(remote_name, scope_type, scope_key, cursor_value, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(remote_name, scope_type, scope_key) DO UPDATE SET
                cursor_value = excluded.cursor_value,
                updated_at = excluded.updated_at",
            params![
                cursor.remote_name,
                cursor.scope_type,
                cursor.scope_key,
                cursor.cursor_value,
                cursor.updated_at,
            ],
        )?;
        Ok(())
    }

    pub fn get_sync_cursor(
        &self,
        remote_name: &str,
        scope_type: &str,
        scope_key: &str,
    ) -> CoreResult<Option<SyncCursorRecord>> {
        self.conn
            .query_row(
                "SELECT remote_name, scope_type, scope_key, cursor_value, updated_at
                 FROM sync_cursors
                 WHERE remote_name = ?1 AND scope_type = ?2 AND scope_key = ?3",
                params![remote_name, scope_type, scope_key],
                |row| {
                    Ok(SyncCursorRecord {
                        remote_name: row.get(0)?,
                        scope_type: row.get(1)?,
                        scope_key: row.get(2)?,
                        cursor_value: row.get(3)?,
                        updated_at: row.get(4)?,
                    })
                },
            )
            .optional()
            .map_err(CoreError::from)
    }

    pub fn list_sync_cursors(&self, remote_name: &str) -> CoreResult<Vec<SyncCursorRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT remote_name, scope_type, scope_key, cursor_value, updated_at
             FROM sync_cursors
             WHERE remote_name = ?1
             ORDER BY scope_type ASC, scope_key ASC",
        )?;
        let rows = stmt.query_map(params![remote_name], |row| {
            Ok(SyncCursorRecord {
                remote_name: row.get(0)?,
                scope_type: row.get(1)?,
                scope_key: row.get(2)?,
                cursor_value: row.get(3)?,
                updated_at: row.get(4)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    // -----------------------------------------------------------------------
    // 10. Outbox Events
    // -----------------------------------------------------------------------

    pub fn enqueue_outbox_event(&self, event: &OutboxEventRecord) -> CoreResult<()> {
        let mask_json = serde_json::to_string(&event.uploaded_mask)?;
        self.conn.execute(
            "INSERT OR IGNORE INTO outbox_events (
                event_id, event_type, session_id, head_id, pack_hash,
                payload_json, hlc, uploaded_mask, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                event.event_id.to_string(),
                event.event_type,
                event.session_id.map(|s| s.to_string()),
                event.head_id.as_ref().map(|h| h.as_str()),
                event.pack_hash.as_ref().map(|p| p.as_str()),
                event.payload_json,
                event.hlc.encode(),
                mask_json,
                event.created_at,
            ],
        )?;
        Ok(())
    }

    pub fn list_pending_outbox_events(
        &self,
        remote_name: &str,
        include_local_only: bool,
        limit: usize,
    ) -> CoreResult<Vec<OutboxEventRecord>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let sql = if include_local_only {
            "SELECT event_id, event_type, session_id, head_id, pack_hash,
                    payload_json, hlc, uploaded_mask, created_at
             FROM outbox_events
             ORDER BY hlc ASC, event_id ASC"
        } else {
            "SELECT event_id, event_type, session_id, head_id, pack_hash,
                    payload_json, hlc, uploaded_mask, created_at
             FROM outbox_events
             WHERE event_type != 'pack_ready'
             ORDER BY hlc ASC, event_id ASC"
        };

        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt.query_map([], row_to_outbox_event)?;
        let mut out = Vec::with_capacity(limit.min(256));
        for row in rows {
            let rec = row?;
            if !rec.uploaded_mask.contains_key(remote_name) {
                out.push(rec);
                if out.len() >= limit {
                    break;
                }
            }
        }
        Ok(out)
    }

    /// Fast, lightweight SQL count returning `(pending_events_count, pending_distinct_sessions_count)`
    /// for `remote_name` (matching `list_pending_outbox_events(remote_name, false, ...)` without
    /// deserializing `payload_json`).
    pub fn count_pending_outbox(&self, remote_name: &str) -> CoreResult<(u64, u64)> {
        let (events, sessions): (i64, i64) = self.conn.query_row(
            "SELECT
                COUNT(*),
                COUNT(DISTINCT NULLIF(session_id, ''))
             FROM outbox_events
             WHERE event_type != 'pack_ready'
               AND (
                   uploaded_mask = '{}'
                   OR NOT json_valid(uploaded_mask)
                   OR json_type(uploaded_mask) != 'object'
                   OR NOT EXISTS (
                       SELECT 1
                       FROM json_each(outbox_events.uploaded_mask)
                       WHERE key = ?1
                   )
               )",
            params![remote_name],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok((events.max(0) as u64, sessions.max(0) as u64))
    }

    pub fn list_all_outbox_events(&self, limit: usize) -> CoreResult<Vec<OutboxEventRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT event_id, event_type, session_id, head_id, pack_hash,
                    payload_json, hlc, uploaded_mask, created_at
             FROM outbox_events
             ORDER BY hlc ASC, event_id ASC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], row_to_outbox_event)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn mark_outbox_events_uploaded(
        &self,
        event_ids: &[Uuid],
        remote_name: &str,
        uploaded_at: &str,
    ) -> CoreResult<usize> {
        let mut updated = 0usize;
        let mut select_stmt = self
            .conn
            .prepare_cached("SELECT uploaded_mask FROM outbox_events WHERE event_id = ?1")?;
        let mut update_stmt = self.conn.prepare_cached(
            "UPDATE outbox_events SET uploaded_mask = ?2 WHERE event_id = ?1",
        )?;

        for id in event_ids {
            let id_str = id.to_string();
            let mask_opt: Option<String> = select_stmt
                .query_row(params![id_str], |r| r.get(0))
                .optional()?;
            if let Some(raw_mask) = mask_opt {
                let mut mask: BTreeMap<String, String> =
                    serde_json::from_str(&raw_mask).unwrap_or_default();
                mask.insert(remote_name.to_string(), uploaded_at.to_string());
                let next_json = serde_json::to_string(&mask)?;
                updated += update_stmt.execute(params![id_str, next_json])?;
            }
        }
        Ok(updated)
    }

    // -----------------------------------------------------------------------
    // 11. DLP Audit Events & Vault Keys
    // -----------------------------------------------------------------------

    pub fn insert_dlp_audit_event(&self, event: &DlpAuditEvent) -> CoreResult<i64> {
        self.conn.execute(
            "INSERT INTO dlp_audit_events (
                session_id, head_id, target_kind, target_ref, rule_id,
                action_taken, match_count, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                event.session_id.to_string(),
                event.head_id.as_str(),
                event.target_kind.as_str(),
                event.target_ref,
                event.rule_id,
                event.action_taken.as_str(),
                event.match_count as i64,
                event.created_at,
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn list_dlp_audit_events(&self, session_id: SessionId) -> CoreResult<Vec<DlpAuditEvent>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, session_id, head_id, target_kind, target_ref, rule_id,
                    action_taken, match_count, created_at
             FROM dlp_audit_events
             WHERE session_id = ?1
             ORDER BY created_at DESC, id DESC",
        )?;
        let rows = stmt.query_map(params![session_id.to_string()], row_to_dlp_audit_event)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn sum_dlp_redactions_by_session(&self) -> CoreResult<HashMap<SessionId, u64>> {
        let mut stmt = self.conn.prepare(
            "SELECT session_id, COALESCE(SUM(MAX(match_count, 1)), 0)
             FROM dlp_audit_events
             GROUP BY session_id",
        )?;
        let rows = stmt.query_map([], |row| {
            let sid_str: String = row.get(0)?;
            let total: i64 = row.get(1)?;
            Ok((parse_col_session_id(&sid_str, 0)?, total.max(0) as u64))
        })?;
        let mut sums = HashMap::new();
        for row in rows {
            let (session_id, total) = row?;
            sums.insert(session_id, total);
        }
        Ok(sums)
    }

    pub fn upsert_vault_key(&self, key: &VaultKeyMeta) -> CoreResult<()> {
        self.conn.execute(
            "INSERT INTO vault_keys (
                key_id, scope_type, scope_id, enc_tier, wrapped_dek_b64,
                kek_ref, status, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(key_id) DO UPDATE SET
                wrapped_dek_b64 = excluded.wrapped_dek_b64,
                kek_ref = excluded.kek_ref,
                status = excluded.status",
            params![
                key.key_id,
                key.scope.scope_type(),
                key.scope.scope_id(),
                key.enc_tier.as_str(),
                key.wrapped_dek_b64,
                key.kek_ref,
                key.status.as_str(),
                key.created_at,
            ],
        )?;
        Ok(())
    }

    pub fn get_vault_key(&self, key_id: &str) -> CoreResult<Option<VaultKeyMeta>> {
        self.conn
            .query_row(
                "SELECT key_id, scope_type, scope_id, enc_tier, wrapped_dek_b64,
                        kek_ref, status, created_at
                 FROM vault_keys
                 WHERE key_id = ?1",
                params![key_id],
                row_to_vault_key,
            )
            .optional()
            .map_err(CoreError::from)
    }

    pub fn list_vault_keys(&self) -> CoreResult<Vec<VaultKeyMeta>> {
        let mut stmt = self.conn.prepare(
            "SELECT key_id, scope_type, scope_id, enc_tier, wrapped_dek_b64,
                    kek_ref, status, created_at
             FROM vault_keys
             ORDER BY created_at DESC, key_id ASC",
        )?;
        let rows = stmt.query_map([], row_to_vault_key)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    // -----------------------------------------------------------------------
    // 12. Full-Text Search (FTS5 Trigram >= 3 chars + LIKE fallback 1-2 chars)
    // -----------------------------------------------------------------------

    /// Searches sessions and turns using FTS5 `trigram` MATCH for queries with >= 3 characters
    /// (with full FTS5 operator/quote escaping), transparently falling back to escaped `LIKE`
    /// queries for 1–2 character CJK or short keywords (e.g. `"支付"`).
    pub fn search_sessions_and_turns(
        &self,
        query: &str,
        limit: usize,
    ) -> CoreResult<SearchResults> {
        let trimmed = query.trim();
        if trimmed.is_empty() || limit == 0 {
            return Ok(SearchResults::default());
        }

        if let Some((fts_expr, short_tokens)) = build_fts5_trigram_query(trimmed) {
            let fetch_limit = if short_tokens.is_empty() {
                limit
            } else {
                limit.saturating_mul(5).max(50)
            };

            let mut sessions = self.search_sessions_fts5(&fts_expr, fetch_limit)?;
            let mut turns = self.search_turns_fts5(&fts_expr, fetch_limit)?;

            if !short_tokens.is_empty() {
                sessions.retain(|hit| {
                    let hay_title = hit.title.to_lowercase();
                    let hay_slug = hit.display_slug.to_lowercase();
                    short_tokens
                        .iter()
                        .all(|tok| hay_title.contains(tok) || hay_slug.contains(tok))
                });
                sessions.truncate(limit);

                turns.retain(|hit| {
                    let hay = hit.content_preview.to_lowercase();
                    short_tokens.iter().all(|tok| hay.contains(tok))
                });
                turns.truncate(limit);
            }

            Ok(SearchResults {
                sessions,
                turns,
                used_fts5: true,
            })
        } else {
            let is_non_ascii = !trimmed.is_ascii();
            let sessions = self.search_sessions_short(trimmed, is_non_ascii, limit)?;
            let turns = self.search_turns_short(trimmed, is_non_ascii, limit)?;
            Ok(SearchResults {
                sessions,
                turns,
                used_fts5: false,
            })
        }
    }

    fn search_sessions_fts5(
        &self,
        fts_expr: &str,
        limit: usize,
    ) -> CoreResult<Vec<SessionSearchHit>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT s.session_id, s.project_id, s.title, s.display_slug,
                    s.origin_harness, s.updated_hlc, m.score
             FROM (
                 SELECT session_id, rank AS score
                 FROM fts_sessions
                 WHERE fts_sessions MATCH ?1
                 ORDER BY rank
                 LIMIT ?2
             ) m
             JOIN sessions s ON s.session_id = m.session_id
             ORDER BY m.score ASC, s.updated_hlc DESC",
        )?;
        let rows = stmt.query_map(params![fts_expr, limit as i64], row_to_session_search_hit)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    fn search_turns_fts5(&self, fts_expr: &str, limit: usize) -> CoreResult<Vec<TurnSearchHit>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT t.turn_hash, t.session_id, t.role, t.source_harness,
                    t.content_preview, t.created_at, t.hlc, m.score
             FROM (
                 SELECT turn_hash, rank AS score
                 FROM fts_turns
                 WHERE fts_turns MATCH ?1
                 ORDER BY rank
                 LIMIT ?2
             ) m
             JOIN turns t ON t.turn_hash = m.turn_hash
             ORDER BY m.score ASC, t.hlc DESC",
        )?;
        let rows = stmt.query_map(params![fts_expr, limit as i64], row_to_turn_search_hit)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    fn search_sessions_short(
        &self,
        needle: &str,
        is_non_ascii: bool,
        limit: usize,
    ) -> CoreResult<Vec<SessionSearchHit>> {
        // Fast path: probe temp.fts_sessions_vocab B-Tree for trigrams starting with `needle`
        // (sub-millisecond even at 100k+ sessions). Falls back to LIKE/instr for very common
        // prefixes (>= 64 distinct trigrams, where sequential scan hits LIMIT immediately) or
        // small tables with unpadded raw-SQL end-of-string entries.
        const VOCAB_TERM_CAP: usize = 64;
        if let Some(terms) =
            self.lookup_fts_vocab_terms("fts_sessions_vocab", needle, VOCAB_TERM_CAP)?
        {
            if !terms.is_empty() && terms.len() < VOCAB_TERM_CAP {
                let expr = terms
                    .iter()
                    .map(|t| quote_fts5_literal(t))
                    .collect::<Vec<_>>()
                    .join(" OR ");
                let mut hits = self.search_sessions_fts5(&expr, limit)?;
                if hits.len() < limit && self.max_table_rowid("sessions")? <= 20_000 {
                    let extra = self.search_sessions_like_scan(needle, is_non_ascii, limit)?;
                    let seen: HashSet<SessionId> = hits.iter().map(|h| h.session_id).collect();
                    for item in extra {
                        if !seen.contains(&item.session_id) {
                            hits.push(item);
                            if hits.len() >= limit {
                                break;
                            }
                        }
                    }
                }
                return Ok(hits);
            }
            if terms.is_empty() && self.max_table_rowid("sessions")? > 20_000 {
                return Ok(Vec::new());
            }
        }

        self.search_sessions_like_scan(needle, is_non_ascii, limit)
    }

    fn search_sessions_like_scan(
        &self,
        needle: &str,
        is_non_ascii: bool,
        limit: usize,
    ) -> CoreResult<Vec<SessionSearchHit>> {
        if is_non_ascii {
            let mut stmt = self.conn.prepare_cached(
                "SELECT session_id, project_id, title, display_slug,
                        origin_harness, updated_hlc, 0.0 AS score
                 FROM sessions
                 WHERE instr(title, ?1) > 0
                 ORDER BY rowid DESC
                 LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![needle, limit as i64], row_to_session_search_hit)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        } else {
            let like_pattern = format!("%{}%", escape_like_literal(needle));
            let mut stmt = self.conn.prepare_cached(
                "SELECT session_id, project_id, title, display_slug,
                        origin_harness, updated_hlc, 0.0 AS score
                 FROM sessions
                 WHERE title LIKE ?1 ESCAPE '\\' OR display_slug LIKE ?1 ESCAPE '\\'
                 ORDER BY rowid DESC
                 LIMIT ?2",
            )?;
            let rows = stmt.query_map(
                params![like_pattern, limit as i64],
                row_to_session_search_hit,
            )?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        }
    }

    fn search_turns_short(
        &self,
        needle: &str,
        is_non_ascii: bool,
        limit: usize,
    ) -> CoreResult<Vec<TurnSearchHit>> {
        const VOCAB_TERM_CAP: usize = 64;
        if let Some(terms) =
            self.lookup_fts_vocab_terms("fts_turns_vocab", needle, VOCAB_TERM_CAP)?
        {
            if !terms.is_empty() && terms.len() < VOCAB_TERM_CAP {
                let expr = terms
                    .iter()
                    .map(|t| quote_fts5_literal(t))
                    .collect::<Vec<_>>()
                    .join(" OR ");
                let mut hits = self.search_turns_fts5(&expr, limit)?;
                if hits.len() < limit && self.max_table_rowid("turns")? <= 20_000 {
                    let extra = self.search_turns_like_scan(needle, is_non_ascii, limit)?;
                    let seen: HashSet<ContentHash> =
                        hits.iter().map(|h| h.turn_hash.clone()).collect();
                    for item in extra {
                        if !seen.contains(&item.turn_hash) {
                            hits.push(item);
                            if hits.len() >= limit {
                                break;
                            }
                        }
                    }
                }
                return Ok(hits);
            }
            if terms.is_empty() && self.max_table_rowid("turns")? > 20_000 {
                return Ok(Vec::new());
            }
        }

        self.search_turns_like_scan(needle, is_non_ascii, limit)
    }

    fn search_turns_like_scan(
        &self,
        needle: &str,
        is_non_ascii: bool,
        limit: usize,
    ) -> CoreResult<Vec<TurnSearchHit>> {
        if is_non_ascii {
            let mut stmt = self.conn.prepare_cached(
                "SELECT turn_hash, session_id, role, source_harness,
                        content_preview, created_at, hlc, 0.0 AS score
                 FROM turns
                 WHERE instr(COALESCE(content_text, content_preview), ?1) > 0
                 ORDER BY rowid DESC
                 LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![needle, limit as i64], row_to_turn_search_hit)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        } else {
            let like_pattern = format!("%{}%", escape_like_literal(needle));
            let mut stmt = self.conn.prepare_cached(
                "SELECT turn_hash, session_id, role, source_harness,
                        content_preview, created_at, hlc, 0.0 AS score
                 FROM turns
                 WHERE COALESCE(content_text, content_preview) LIKE ?1 ESCAPE '\\'
                 ORDER BY rowid DESC
                 LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![like_pattern, limit as i64], row_to_turn_search_hit)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        }
    }

    fn lookup_fts_vocab_terms(
        &self,
        vocab_table: &str,
        needle: &str,
        cap: usize,
    ) -> CoreResult<Option<Vec<String>>> {
        let lower = needle.to_lowercase();
        let Some(upper) = next_utf8_prefix(&lower) else {
            return Ok(None);
        };
        let sql = format!(
            "SELECT term FROM temp.{vocab_table} WHERE term >= ?1 AND term < ?2 LIMIT ?3"
        );
        let mut stmt = match self.conn.prepare_cached(&sql) {
            Ok(s) => s,
            Err(_) => return Ok(None),
        };
        let rows = stmt.query_map(params![lower, upper, cap as i64], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(Some(out))
    }

    fn max_table_rowid(&self, table: &str) -> CoreResult<i64> {
        let sql = format!("SELECT COALESCE(MAX(rowid), 0) FROM {table}");
        let max_id: i64 = self.conn.query_row(&sql, [], |r| r.get(0))?;
        Ok(max_id)
    }
}

// ---------------------------------------------------------------------------
// FTS5 Escaping & Helper Utilities
// ---------------------------------------------------------------------------

/// Builds a safe, operator-injection-proof FTS5 `trigram` MATCH expression.
///
/// Returns `None` when `trimmed` has fewer than 3 Unicode scalar values (triggering `LIKE` fallback).
pub fn build_fts5_trigram_query(trimmed: &str) -> Option<(String, Vec<String>)> {
    if trimmed.chars().count() < 3 {
        return None;
    }

    let mut long_terms = Vec::new();
    let mut short_terms = Vec::new();

    for token in trimmed.split_whitespace() {
        if token.chars().count() >= 3 {
            long_terms.push(quote_fts5_literal(token));
        } else if !token.is_empty() {
            short_terms.push(token.to_lowercase());
        }
    }

    if long_terms.is_empty() {
        // Entire string is >= 3 chars (e.g. "a b") -> match whole phrase literally.
        Some((quote_fts5_literal(trimmed), Vec::new()))
    } else {
        Some((long_terms.join(" "), short_terms))
    }
}

fn quote_fts5_literal(raw: &str) -> String {
    let escaped = raw.replace('"', "\"\"");
    format!("\"{escaped}\"")
}

fn escape_like_literal(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            other => out.push(other),
        }
    }
    out
}

/// Computes the smallest Unicode string strictly greater than every string having prefix `s`
/// (leveraging UTF-8's exact preservation of Unicode scalar ordering for B-Tree range seeks).
fn next_utf8_prefix(s: &str) -> Option<String> {
    let mut chars: Vec<char> = s.chars().collect();
    while let Some(last) = chars.pop() {
        let mut code = last as u32 + 1;
        if (0xD800..=0xDFFF).contains(&code) {
            code = 0xE000;
        }
        if let Some(next_ch) = char::from_u32(code) {
            chars.push(next_ch);
            return Some(chars.into_iter().collect());
        }
    }
    None
}

fn table_columns(conn: &Connection, table: &str) -> CoreResult<HashSet<String>> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
    let mut cols = HashSet::new();
    for r in rows {
        cols.insert(r?);
    }
    Ok(cols)
}

fn row_to_remote_object(row: &Row<'_>) -> rusqlite::Result<RemoteObjectRecord> {
    let remote_name: String = row.get(0)?;
    let object_kind: String = row.get(1)?;
    let object_hash: String = row.get(2)?;
    let wire_bytes: i64 = row.get(3)?;
    let synced_at: String = row.get(4)?;
    let packfile_key: Option<String> = row.get(5)?;
    let pack_offset: Option<i64> = row.get(6)?;
    let pack_length: Option<i64> = row.get(7)?;
    let pack_class_opt: Option<String> = row.get(8)?;

    let pack_class = pack_class_opt
        .as_deref()
        .map(|s| PackClass::from_str(s).map_err(|e| col_err(8, e)))
        .transpose()?;

    Ok(RemoteObjectRecord {
        remote_name,
        object_kind,
        object_hash,
        wire_bytes: wire_bytes.max(0) as u64,
        synced_at,
        packfile_key,
        pack_offset: pack_offset.map(|v| v.max(0) as u64),
        pack_length: pack_length.map(|v| v.clamp(0, i64::from(u32::MAX)) as u32),
        pack_class,
    })
}

/// Returns the largest valid UTF-8 character boundary `<= max_bytes` in `s` (MSRV 1.82-safe).
fn floor_char_boundary(s: &str, max_bytes: usize) -> usize {
    if max_bytes >= s.len() {
        return s.len();
    }
    let mut idx = max_bytes;
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

/// Formats turn text for `fts_turns` indexing while leaving `turns.content_text` 100% lossless.
///
/// `Message`, `Checkpoint`, and `Synthesize` turns are indexed in full; bulky raw
/// `ToolResult`, `ToolCall`, and `SystemEvent` dumps are capped at [`FTS_TOOL_TURN_MAX_BYTES`]
/// on a valid UTF-8 boundary. Trailing spaces ensure short end-of-string trigrams exist.
fn format_fts_turn_content(turn_type: TurnType, content: &str) -> String {
    let slice = match turn_type {
        TurnType::Message | TurnType::Checkpoint | TurnType::Synthesize => content,
        TurnType::ToolResult | TurnType::ToolCall | TurnType::SystemEvent => {
            let end = floor_char_boundary(content, FTS_TOOL_TURN_MAX_BYTES);
            &content[..end]
        }
    };
    format!("{slice}  ")
}

fn init_temp_fts_vocab_on(conn: &Connection) -> CoreResult<()> {
    conn.execute_batch(
        "CREATE VIRTUAL TABLE IF NOT EXISTS temp.fts_sessions_vocab
             USING fts5vocab(main, fts_sessions, row);
         CREATE VIRTUAL TABLE IF NOT EXISTS temp.fts_turns_vocab
             USING fts5vocab(main, fts_turns, row);",
    )?;
    Ok(())
}

fn apply_rw_pragmas(conn: &Connection) -> CoreResult<()> {
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;
         PRAGMA temp_store = MEMORY;
         PRAGMA cache_size = -65536;
         PRAGMA mmap_size = 268435456;
         PRAGMA wal_autocheckpoint = 1000;",
    )?;
    Ok(())
}

fn apply_ro_pragmas(conn: &Connection) -> CoreResult<()> {
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;
         PRAGMA temp_store = MEMORY;
         PRAGMA cache_size = -65536;
         PRAGMA mmap_size = 268435456;",
    )?;
    Ok(())
}

const fn bool_to_int(v: bool) -> i64 {
    if v {
        1
    } else {
        0
    }
}

trait DrainSetExt<T> {
    fn drain_to_vec(&mut self) -> Vec<T>;
}

impl<T: Ord> DrainSetExt<T> for BTreeSet<T> {
    fn drain_to_vec(&mut self) -> Vec<T> {
        std::mem::take(self).into_iter().collect()
    }
}

// ---------------------------------------------------------------------------
// SQLite Row Decoders
// ---------------------------------------------------------------------------

fn col_err(col: usize, err: impl std::fmt::Display) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(
        col,
        rusqlite::types::Type::Text,
        Box::new(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            err.to_string(),
        )),
    )
}

fn parse_col_hlc(s: &str, col: usize) -> rusqlite::Result<Hlc> {
    Hlc::from_str(s).map_err(|e| col_err(col, e))
}

fn parse_col_hash(s: &str, col: usize) -> rusqlite::Result<ContentHash> {
    ContentHash::parse(s).map_err(|e| col_err(col, e))
}

fn parse_col_session_id(s: &str, col: usize) -> rusqlite::Result<SessionId> {
    SessionId::from_str(s).map_err(|e| col_err(col, e))
}

fn parse_col_harness(s: &str, col: usize) -> rusqlite::Result<HarnessId> {
    HarnessId::from_str(s).map_err(|e| col_err(col, e))
}

fn row_to_project(row: &Row<'_>) -> rusqlite::Result<Project> {
    let project_id_str: String = row.get(0)?;
    let org_id_str: String = row.get(1)?;
    let name: String = row.get(2)?;
    let name_hlc_str: String = row.get(3)?;
    let kind_str: String = row.get(4)?;
    let git_root_commit: Option<String> = row.get(5)?;
    let git_remote_url: Option<String> = row.get(6)?;
    let harnesses_json: String = row.get(7)?;
    let created_at: String = row.get(8)?;
    let updated_hlc_str: String = row.get(9)?;

    let harnesses: Vec<HarnessId> =
        serde_json::from_str(&harnesses_json).map_err(|e| col_err(7, e))?;

    Ok(Project {
        project_id: ProjectId::new(project_id_str).map_err(|e| col_err(0, e))?,
        org_id: OrgId::new(org_id_str).map_err(|e| col_err(1, e))?,
        name,
        name_hlc: parse_col_hlc(&name_hlc_str, 3)?,
        kind: ProjectKind::from_str(&kind_str).map_err(|e| col_err(4, e))?,
        git_root_commit,
        git_remote_url,
        harnesses,
        created_at,
        updated_hlc: parse_col_hlc(&updated_hlc_str, 9)?,
    })
}

fn row_to_session(row: &Row<'_>) -> rusqlite::Result<Session> {
    let sid_str: String = row.get(0)?;
    let org_str: String = row.get(1)?;
    let pid_str: String = row.get(2)?;
    let display_slug: String = row.get(3)?;
    let title: String = row.get(4)?;
    let title_hlc_str: String = row.get(5)?;
    let harness_str: String = row.get(6)?;
    let origin_conversation_id: Option<String> = row.get(7)?;
    let origin_device_id: String = row.get(8)?;
    let vis_str: String = row.get(9)?;
    let vis_hlc_str: String = row.get(10)?;
    let archived_int: i64 = row.get(11)?;
    let archived_hlc_str: String = row.get(12)?;
    let created_at: String = row.get(13)?;
    let updated_hlc_str: String = row.get(14)?;

    Ok(Session {
        session_id: parse_col_session_id(&sid_str, 0)?,
        org_id: OrgId::new(org_str).map_err(|e| col_err(1, e))?,
        project_id: ProjectId::new(pid_str).map_err(|e| col_err(2, e))?,
        display_slug,
        title,
        title_hlc: parse_col_hlc(&title_hlc_str, 5)?,
        origin_harness: parse_col_harness(&harness_str, 6)?,
        origin_conversation_id,
        origin_device_id,
        visibility: SessionVisibility::from_str(&vis_str).map_err(|e| col_err(9, e))?,
        visibility_hlc: parse_col_hlc(&vis_hlc_str, 10)?,
        archived: archived_int != 0,
        archived_hlc: parse_col_hlc(&archived_hlc_str, 12)?,
        created_at,
        updated_hlc: parse_col_hlc(&updated_hlc_str, 14)?,
    })
}

fn row_to_head(row: &Row<'_>) -> rusqlite::Result<SessionHead> {
    let sid_str: String = row.get(0)?;
    let head_id_str: String = row.get(1)?;
    let owner_device_id: String = row.get(2)?;
    let owner_actor_id: Option<String> = row.get(3)?;
    let harness_str: String = row.get(4)?;
    let source_conversation_id: Option<String> = row.get(5)?;
    let snap_hash_opt: Option<String> = row.get(6)?;
    let tip_hash_opt: Option<String> = row.get(7)?;
    let forked_head_opt: Option<String> = row.get(8)?;
    let forked_turn_opt: Option<String> = row.get(9)?;
    let fork_reason_opt: Option<String> = row.get(10)?;
    let status_str: String = row.get(11)?;
    let turn_count: i64 = row.get(12)?;
    let artifact_count: i64 = row.get(13)?;
    let has_native_mirror: i64 = row.get(14)?;
    let native_mirror_hydrated: i64 = row.get(15)?;
    let native_mirror_redacted: i64 = row.get(16)?;
    let last_turn_at: Option<String> = row.get(17)?;
    let updated_hlc_str: String = row.get(18)?;

    let forked_from = match (forked_head_opt, fork_reason_opt) {
        (Some(fh), Some(fr)) => Some(HeadForkOrigin {
            head_id: HeadId::parse(fh).map_err(|e| col_err(8, e))?,
            turn_hash: forked_turn_opt
                .as_deref()
                .map(|s| parse_col_hash(s, 9))
                .transpose()?,
            snapshot_hash: None,
            reason: ForkReason::from_str(&fr).map_err(|e| col_err(10, e))?,
        }),
        _ => None,
    };

    Ok(SessionHead {
        session_id: parse_col_session_id(&sid_str, 0)?,
        head_id: HeadId::parse(head_id_str).map_err(|e| col_err(1, e))?,
        owner_device_id,
        owner_actor_id,
        harness: parse_col_harness(&harness_str, 4)?,
        source_conversation_id,
        head_snapshot_hash: snap_hash_opt
            .as_deref()
            .map(|s| parse_col_hash(s, 6))
            .transpose()?,
        tip_turn_hash: tip_hash_opt
            .as_deref()
            .map(|s| parse_col_hash(s, 7))
            .transpose()?,
        forked_from,
        status: HeadStatus::from_str(&status_str).map_err(|e| col_err(11, e))?,
        turn_count: turn_count.max(0) as u64,
        artifact_count: artifact_count.max(0) as u64,
        has_native_mirror: has_native_mirror != 0,
        native_mirror_hydrated: native_mirror_hydrated != 0,
        native_mirror_redacted: native_mirror_redacted != 0,
        last_turn_at,
        updated_hlc: parse_col_hlc(&updated_hlc_str, 18)?,
    })
}

fn row_to_binding(row: &Row<'_>) -> rusqlite::Result<LocalHeadBinding> {
    let harness_str: String = row.get(0)?;
    let source_conversation_id: String = row.get(1)?;
    let sid_str: String = row.get(2)?;
    let head_id_str: String = row.get(3)?;
    let pid_str: String = row.get(4)?;
    let last_ingested_mtime_ms: Option<i64> = row.get(5)?;
    let last_ingested_turn_cnt: i64 = row.get(6)?;
    let bound_at: String = row.get(7)?;

    Ok(LocalHeadBinding {
        harness: parse_col_harness(&harness_str, 0)?,
        source_conversation_id,
        session_id: parse_col_session_id(&sid_str, 2)?,
        head_id: HeadId::parse(head_id_str).map_err(|e| col_err(3, e))?,
        bound_project_id: ProjectId::new(pid_str).map_err(|e| col_err(4, e))?,
        last_ingested_mtime_ms,
        last_ingested_turn_cnt: last_ingested_turn_cnt.max(0) as u64,
        bound_at,
    })
}

fn row_to_turn_without_parents(row: &Row<'_>) -> rusqlite::Result<TurnObject> {
    let hash_str: String = row.get(0)?;
    let sid_str: String = row.get(1)?;
    let seq_hint: i64 = row.get(2)?;
    let step_index: Option<i64> = row.get(3)?;
    let role_str: String = row.get(4)?;
    let type_str: String = row.get(5)?;
    let harness_str: String = row.get(6)?;
    let source_device: String = row.get(7)?;
    let model: Option<String> = row.get(8)?;
    let status_str: String = row.get(9)?;
    let commit_sha: Option<String> = row.get(10)?;
    let branch: Option<String> = row.get(11)?;
    let pr_url: Option<String> = row.get(12)?;
    let in_tok: Option<i64> = row.get(13)?;
    let out_tok: Option<i64> = row.get(14)?;
    let cache_tok: Option<i64> = row.get(15)?;
    let content_preview: String = row.get(16)?;
    let content_text: Option<String> = row.get(17)?;
    let pack_hash_opt: Option<String> = row.get(18)?;
    let dlp_redactions: i64 = row.get(19)?;
    let created_at: String = row.get(20)?;
    let hlc_str: String = row.get(21)?;

    let code_provenance = if commit_sha.is_some() || branch.is_some() || pr_url.is_some() {
        Some(CodeProvenance {
            commit_sha,
            branch,
            worktree: None,
            pr_url,
        })
    } else {
        None
    };

    let usage = if in_tok.is_some() || out_tok.is_some() || cache_tok.is_some() {
        Some(TokenUsage {
            input_tokens: in_tok.map(|v| v.max(0) as u64),
            output_tokens: out_tok.map(|v| v.max(0) as u64),
            cache_read_tokens: cache_tok.map(|v| v.max(0) as u64),
            total_tokens: None,
        })
    } else {
        None
    };

    Ok(TurnObject {
        turn_hash: parse_col_hash(&hash_str, 0)?,
        session_id: parse_col_session_id(&sid_str, 1)?,
        parent_turn_ids: Vec::new(),
        seq_hint: seq_hint.max(0) as u64,
        step_index: step_index.map(|v| v.max(0) as u64),
        role: TurnRole::from_str(&role_str).map_err(|e| col_err(4, e))?,
        turn_type: TurnType::from_str(&type_str).map_err(|e| col_err(5, e))?,
        source_harness: parse_col_harness(&harness_str, 6)?,
        source_device,
        model,
        status: TurnStatus::from_str(&status_str).map_err(|e| col_err(9, e))?,
        code_provenance,
        usage,
        content: content_text.unwrap_or(content_preview),
        thinking: None,
        tool_calls: Vec::new(),
        pack_hash: pack_hash_opt
            .as_deref()
            .map(|s| parse_col_hash(s, 18))
            .transpose()?,
        dlp_redactions: dlp_redactions.max(0) as u32,
        created_at,
        hlc: parse_col_hlc(&hlc_str, 21)?,
        metadata: None,
    })
}

fn row_to_snapshot_without_artifacts(row: &Row<'_>) -> rusqlite::Result<SnapshotObject> {
    let hash_str: String = row.get(0)?;
    let sid_str: String = row.get(1)?;
    let head_id_str: String = row.get(2)?;
    let parent_snap_opt: Option<String> = row.get(3)?;
    let tip_turn_opt: Option<String> = row.get(4)?;
    let kind_str: String = row.get(5)?;
    let checkpoint_name: Option<String> = row.get(6)?;
    let ctx_sha_opt: Option<String> = row.get(7)?;
    let pack_hash_opt: Option<String> = row.get(8)?;
    let created_at: String = row.get(9)?;
    let hlc_str: String = row.get(10)?;

    Ok(SnapshotObject {
        snapshot_hash: parse_col_hash(&hash_str, 0)?,
        session_id: parse_col_session_id(&sid_str, 1)?,
        head_id: HeadId::parse(head_id_str).map_err(|e| col_err(2, e))?,
        parent_snapshot_hash: parent_snap_opt
            .as_deref()
            .map(|s| parse_col_hash(s, 3))
            .transpose()?,
        tip_turn_hash: tip_turn_opt
            .as_deref()
            .map(|s| parse_col_hash(s, 4))
            .transpose()?,
        snapshot_kind: SnapshotKind::from_str(&kind_str).map_err(|e| col_err(5, e))?,
        checkpoint_name,
        context_blob_sha256: ctx_sha_opt
            .as_deref()
            .map(|s| parse_col_hash(s, 7))
            .transpose()?,
        artifacts: Vec::new(),
        pack_hash: pack_hash_opt
            .as_deref()
            .map(|s| parse_col_hash(s, 8))
            .transpose()?,
        created_at,
        hlc: parse_col_hlc(&hlc_str, 10)?,
    })
}

fn row_to_artifact_entry(row: &Row<'_>) -> rusqlite::Result<ArtifactEntry> {
    let relative_path: String = row.get(0)?;
    let kind_str: String = row.get(1)?;
    let sha_str: String = row.get(2)?;
    let size_bytes: i64 = row.get(3)?;
    let mime_type: Option<String> = row.get(4)?;
    let chunks_json: String = row.get(5)?;
    let dlp_str: String = row.get(6)?;

    let chunk_hashes: Vec<ContentHash> =
        serde_json::from_str(&chunks_json).map_err(|e| col_err(5, e))?;

    Ok(ArtifactEntry {
        relative_path,
        artifact_kind: ArtifactKind::from_str(&kind_str).map_err(|e| col_err(1, e))?,
        content_sha256: parse_col_hash(&sha_str, 2)?,
        size_bytes: size_bytes.max(0) as u64,
        mime_type,
        chunk_hashes,
        dlp_status: DlpStatus::from_str(&dlp_str).map_err(|e| col_err(6, e))?,
    })
}

fn row_to_outbox_event(row: &Row<'_>) -> rusqlite::Result<OutboxEventRecord> {
    let event_id_str: String = row.get(0)?;
    let event_type: String = row.get(1)?;
    let sid_opt: Option<String> = row.get(2)?;
    let head_opt: Option<String> = row.get(3)?;
    let pack_opt: Option<String> = row.get(4)?;
    let payload_json: String = row.get(5)?;
    let hlc_str: String = row.get(6)?;
    let mask_json: String = row.get(7)?;
    let created_at: String = row.get(8)?;

    let event_id = Uuid::parse_str(&event_id_str).map_err(|e| col_err(0, e))?;
    let uploaded_mask: BTreeMap<String, String> =
        serde_json::from_str(&mask_json).map_err(|e| col_err(7, e))?;

    Ok(OutboxEventRecord {
        event_id,
        event_type,
        session_id: sid_opt
            .as_deref()
            .map(|s| parse_col_session_id(s, 2))
            .transpose()?,
        head_id: head_opt
            .map(HeadId::parse)
            .transpose()
            .map_err(|e| col_err(3, e))?,
        pack_hash: pack_opt
            .as_deref()
            .map(|s| parse_col_hash(s, 4))
            .transpose()?,
        payload_json,
        hlc: parse_col_hlc(&hlc_str, 6)?,
        uploaded_mask,
        created_at,
    })
}

fn row_to_dlp_audit_event(row: &Row<'_>) -> rusqlite::Result<DlpAuditEvent> {
    let id: i64 = row.get(0)?;
    let sid_str: String = row.get(1)?;
    let head_str: String = row.get(2)?;
    let kind_str: String = row.get(3)?;
    let target_ref: String = row.get(4)?;
    let rule_id: String = row.get(5)?;
    let action_str: String = row.get(6)?;
    let match_count: i64 = row.get(7)?;
    let created_at: String = row.get(8)?;

    Ok(DlpAuditEvent {
        id: Some(id),
        session_id: parse_col_session_id(&sid_str, 1)?,
        head_id: HeadId::parse(head_str).map_err(|e| col_err(2, e))?,
        target_kind: DlpTargetKind::from_str(&kind_str).map_err(|e| col_err(3, e))?,
        target_ref,
        rule_id,
        action_taken: DlpActionTaken::from_str(&action_str).map_err(|e| col_err(6, e))?,
        match_count: match_count.max(0) as u32,
        created_at,
    })
}

fn row_to_vault_key(row: &Row<'_>) -> rusqlite::Result<VaultKeyMeta> {
    let key_id: String = row.get(0)?;
    let scope_type: String = row.get(1)?;
    let scope_id: String = row.get(2)?;
    let enc_tier_str: String = row.get(3)?;
    let wrapped_dek_b64: String = row.get(4)?;
    let kek_ref: String = row.get(5)?;
    let status_str: String = row.get(6)?;
    let created_at: String = row.get(7)?;

    let scope = match scope_type.as_str() {
        "vault" => KeyScope::Vault(scope_id),
        "project" => KeyScope::Project(ProjectId::new(scope_id).map_err(|e| col_err(2, e))?),
        "session" => KeyScope::Session(parse_col_session_id(&scope_id, 2)?),
        other => return Err(col_err(1, format!("unknown scope_type '{other}'"))),
    };

    Ok(VaultKeyMeta {
        key_id,
        scope,
        enc_tier: EncTier::from_str(&enc_tier_str).map_err(|e| col_err(3, e))?,
        wrapped_dek_b64,
        kek_ref,
        status: VaultKeyStatus::from_str(&status_str).map_err(|e| col_err(6, e))?,
        created_at,
    })
}

fn row_to_session_search_hit(row: &Row<'_>) -> rusqlite::Result<SessionSearchHit> {
    let sid_str: String = row.get(0)?;
    let pid_str: String = row.get(1)?;
    let title: String = row.get(2)?;
    let display_slug: String = row.get(3)?;
    let harness_str: String = row.get(4)?;
    let hlc_str: String = row.get(5)?;
    let score: f64 = row.get(6)?;

    Ok(SessionSearchHit {
        session_id: parse_col_session_id(&sid_str, 0)?,
        project_id: ProjectId::new(pid_str).map_err(|e| col_err(1, e))?,
        title,
        display_slug,
        origin_harness: parse_col_harness(&harness_str, 4)?,
        updated_hlc: parse_col_hlc(&hlc_str, 5)?,
        score,
    })
}

fn row_to_turn_search_hit(row: &Row<'_>) -> rusqlite::Result<TurnSearchHit> {
    let hash_str: String = row.get(0)?;
    let sid_str: String = row.get(1)?;
    let role_str: String = row.get(2)?;
    let harness_str: String = row.get(3)?;
    let content_preview: String = row.get(4)?;
    let created_at: String = row.get(5)?;
    let hlc_str: String = row.get(6)?;
    let score: f64 = row.get(7)?;

    Ok(TurnSearchHit {
        turn_hash: parse_col_hash(&hash_str, 0)?,
        session_id: parse_col_session_id(&sid_str, 1)?,
        role: TurnRole::from_str(&role_str).map_err(|e| col_err(2, e))?,
        source_harness: parse_col_harness(&harness_str, 3)?,
        content_preview,
        created_at,
        hlc: parse_col_hlc(&hlc_str, 6)?,
        score,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hash::hash_turn;
    use crate::hlc::HlcClock;

    fn sample_project(clock: &HlcClock, id: &str, name: &str, harnesses: Vec<HarnessId>) -> Project {
        let hlc = clock.tick();
        Project {
            project_id: ProjectId::new(id).unwrap(),
            org_id: OrgId::local(),
            name: name.to_string(),
            name_hlc: hlc,
            kind: ProjectKind::Git,
            git_root_commit: Some("1111111111111111111111111111111111111111".to_string()),
            git_remote_url: Some("github.com/huma/demo".to_string()),
            harnesses,
            created_at: "2026-12-03T10:00:00Z".to_string(),
            updated_hlc: hlc,
        }
    }

    #[test]
    fn opens_with_wal_pragmas_and_all_spec_tables() {
        let tmp = tempfile::tempdir().unwrap();
        let db_path = tmp.path().join("index.db");
        let db = V2Database::open(&db_path).unwrap();
        assert_eq!(db.schema_version().unwrap(), CURRENT_SCHEMA_VERSION);
        // Re-running migrations is idempotent
        assert_eq!(db.run_migrations().unwrap(), CURRENT_SCHEMA_VERSION);

        db.with_raw_connection(|conn| {
            let mode: String = conn.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
            assert_eq!(mode.to_ascii_lowercase(), "wal");
            let fk: i64 = conn.query_row("PRAGMA foreign_keys", [], |r| r.get(0))?;
            assert_eq!(fk, 1);

            let expected_tables = [
                "schema_migrations",
                "projects",
                "sessions",
                "session_heads",
                "local_head_bindings",
                "turns",
                "turn_parents",
                "snapshots",
                "snapshot_artifacts",
                "local_chunks",
                "remote_objects",
                "session_tags",
                "sync_cursors",
                "outbox_events",
                "dlp_audit_events",
                "vault_keys",
                "fts_sessions",
                "fts_turns",
            ];
            for table in expected_tables {
                let exists: Option<String> = conn
                    .query_row(
                        "SELECT name FROM sqlite_master WHERE type='table' AND name=?1",
                        params![table],
                        |r| r.get(0),
                    )
                    .optional()?;
                assert!(exists.is_some(), "missing table {table}");
            }
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn project_lww_name_and_orset_harnesses_plus_tags_orset() {
        let db = V2Database::open_in_memory().unwrap();
        let clock = HlcClock::for_device("pc-1");

        let p1 = sample_project(&clock, "git-0011223344556677", "Old Name", vec![HarnessId::Codex]);
        let old_hlc = p1.name_hlc;
        db.upsert_project(&p1).unwrap();

        let mut p2 = sample_project(
            &clock,
            "git-0011223344556677",
            "New Name",
            vec![HarnessId::Antigravity],
        );
        let merged = db.upsert_project(&p2).unwrap();
        assert_eq!(merged.name, "New Name");
        assert_eq!(merged.harnesses, vec![HarnessId::Antigravity, HarnessId::Codex]);

        // Stale name update with older HLC MUST NOT overwrite name, but still unions harness!
        p2.name = "Stale Name".to_string();
        p2.name_hlc = old_hlc;
        p2.harnesses = vec![HarnessId::ClaudeCode];
        let merged2 = db.upsert_project(&p2).unwrap();
        assert_eq!(merged2.name, "New Name");
        assert_eq!(
            merged2.harnesses,
            vec![
                HarnessId::Antigravity,
                HarnessId::ClaudeCode,
                HarnessId::Codex
            ]
        );

        // OR-Set tags (Add-Wins)
        let sid = SessionId::new_random_v7();
        let shlc = clock.tick();
        db.upsert_session(&Session {
            session_id: sid,
            org_id: OrgId::local(),
            project_id: merged2.project_id.clone(),
            display_slug: "demo".to_string(),
            title: "Demo".to_string(),
            title_hlc: shlc,
            origin_harness: HarnessId::Codex,
            origin_conversation_id: None,
            origin_device_id: "pc-1".to_string(),
            visibility: SessionVisibility::Private,
            visibility_hlc: shlc,
            archived: false,
            archived_hlc: shlc,
            created_at: "2026-12-03T10:00:00Z".to_string(),
            updated_hlc: shlc,
        })
        .unwrap();

        let t1 = clock.tick();
        let t2 = clock.tick();
        let t3 = clock.tick();
        db.add_session_tag(sid, "rust", t1).unwrap();
        db.add_session_tag(sid, "sync", t1).unwrap();
        assert_eq!(db.list_active_session_tags(sid).unwrap(), vec!["rust", "sync"]);

        db.remove_session_tag(sid, "sync", t2).unwrap();
        assert_eq!(db.list_active_session_tags(sid).unwrap(), vec!["rust"]);

        // Re-adding at newer HLC revives tag (Add-Wins)
        db.add_session_tag(sid, "sync", t3).unwrap();
        assert_eq!(db.list_active_session_tags(sid).unwrap(), vec!["rust", "sync"]);
    }

    #[test]
    fn fts5_trigram_and_short_cjk_like_search_handle_operators_safely() {
        let db = V2Database::open_in_memory().unwrap();
        let clock = HlcClock::for_device("pc-1");
        let proj = sample_project(&clock, "git-1234567890abcdef", "huma", vec![HarnessId::Antigravity]);
        db.upsert_project(&proj).unwrap();

        let sid = SessionId::new_random_v7();
        let shlc = clock.tick();
        db.upsert_session(&Session {
            session_id: sid,
            org_id: OrgId::local(),
            project_id: proj.project_id.clone(),
            display_slug: "session".to_string(),
            title: "帮我重构支付与登录超时问题".to_string(),
            title_hlc: shlc,
            origin_harness: HarnessId::Antigravity,
            origin_conversation_id: Some("conv-fts".to_string()),
            origin_device_id: "pc-1".to_string(),
            visibility: SessionVisibility::Private,
            visibility_hlc: shlc,
            archived: false,
            archived_hlc: shlc,
            created_at: "2026-12-03T10:00:00Z".to_string(),
            updated_hlc: shlc,
        })
        .unwrap();

        let mut turn = TurnObject {
            turn_hash: ContentHash::from_bytes([0u8; 32]),
            session_id: sid,
            parent_turn_ids: vec![],
            seq_hint: 1,
            step_index: Some(0),
            role: TurnRole::User,
            turn_type: TurnType::Message,
            source_harness: HarnessId::Antigravity,
            source_device: "pc-1".to_string(),
            model: None,
            status: TurnStatus::Completed,
            code_provenance: None,
            usage: None,
            content: "Implement FastCDC \"quoted\" OR NOT -operator 支付网关重构".to_string(),
            thinking: None,
            tool_calls: vec![],
            pack_hash: None,
            dlp_redactions: 0,
            created_at: "2026-12-03T10:00:01Z".to_string(),
            hlc: clock.tick(),
            metadata: None,
        };
        turn.turn_hash = hash_turn(&turn.hash_input()).unwrap();
        db.insert_turn(&turn).unwrap();

        // >= 3 char Chinese FTS5 trigram query
        let res_zh = db.search_sessions_and_turns("重构支付", 10).unwrap();
        assert!(res_zh.used_fts5);
        assert_eq!(res_zh.sessions.len(), 1);

        // 2-char Chinese short query falls back transparently to LIKE
        let res_short = db.search_sessions_and_turns("支付", 10).unwrap();
        assert!(!res_short.used_fts5);
        assert_eq!(res_short.sessions.len(), 1);
        assert_eq!(res_short.turns.len(), 1);

        // Quotes and FTS5 boolean operators never cause syntax errors
        let res_ops = db
            .search_sessions_and_turns("\"quoted\" OR NOT -operator", 10)
            .unwrap();
        assert!(res_ops.used_fts5);
        assert_eq!(res_ops.turns.len(), 1);
    }

    #[test]
    fn count_pending_outbox_tracks_events_and_distinct_sessions_across_uploads() {
        let db = V2Database::open_in_memory().unwrap();
        let clock = HlcClock::for_device("pc-1");
        let remote = "huma-gdrive.prod-1";
        let other_remote = "cf-r2";

        // Empty table returns (0, 0)
        assert_eq!(db.count_pending_outbox(remote).unwrap(), (0, 0));

        let sid1 = SessionId::new_random_v7();
        let sid2 = SessionId::new_random_v7();

        let make_ev = |event_type: &str, session_id: Option<SessionId>| OutboxEventRecord {
            event_id: Uuid::now_v7(),
            event_type: event_type.to_string(),
            session_id,
            head_id: None,
            pack_hash: None,
            payload_json: "{\"opaque\":true}".to_string(),
            hlc: clock.tick(),
            uploaded_mask: BTreeMap::new(),
            created_at: "2026-12-04T06:00:00Z".to_string(),
        };

        // 1 project_upsert (session_id = None), 2 events for sid1, 1 event for sid2, 1 local-only pack_ready
        let ev_proj = make_ev("project_upsert", None);
        let ev_s1_a = make_ev("session_upsert", Some(sid1));
        let ev_s1_b = make_ev("head_advance", Some(sid1));
        let ev_s2_a = make_ev("head_advance", Some(sid2));
        let ev_local_only = make_ev("pack_ready", Some(sid2));

        for ev in [&ev_proj, &ev_s1_a, &ev_s1_b, &ev_s2_a, &ev_local_only] {
            db.enqueue_outbox_event(ev).unwrap();
        }

        // Excludes `pack_ready`; counts 4 remote events across 2 distinct non-NULL sessions
        assert_eq!(db.count_pending_outbox(remote).unwrap(), (4, 2));
        assert_eq!(
            db.list_pending_outbox_events(remote, false, 100).unwrap().len() as u64,
            4
        );

        // Marking 1 of sid1's 2 events uploaded reduces event count to 3, distinct sessions stays 2
        db.mark_outbox_events_uploaded(&[ev_s1_a.event_id], remote, "2026-12-04T06:01:00Z")
            .unwrap();
        assert_eq!(db.count_pending_outbox(remote).unwrap(), (3, 2));
        // Other remote is unaffected
        assert_eq!(db.count_pending_outbox(other_remote).unwrap(), (4, 2));

        // Marking sid1's second event uploaded drops both counts to (2, 1)
        db.mark_outbox_events_uploaded(&[ev_s1_b.event_id], remote, "2026-12-04T06:02:00Z")
            .unwrap();
        assert_eq!(db.count_pending_outbox(remote).unwrap(), (2, 1));

        // Marking sid2's event uploaded leaves only project_upsert -> (1, 0)
        db.mark_outbox_events_uploaded(&[ev_s2_a.event_id], remote, "2026-12-04T06:03:00Z")
            .unwrap();
        assert_eq!(db.count_pending_outbox(remote).unwrap(), (1, 0));

        // Marking project_upsert uploaded reaches (0, 0) while other_remote still has (4, 2)
        db.mark_outbox_events_uploaded(&[ev_proj.event_id], remote, "2026-12-04T06:04:00Z")
            .unwrap();
        assert_eq!(db.count_pending_outbox(remote).unwrap(), (0, 0));
        assert_eq!(db.count_pending_outbox(other_remote).unwrap(), (4, 2));

        // DbTx::count_pending_outbox matches V2Database::count_pending_outbox inside a transaction
        db.with_immediate_tx(|tx| {
            assert_eq!(tx.count_pending_outbox(remote)?, (0, 0));
            assert_eq!(tx.count_pending_outbox(other_remote)?, (4, 2));
            Ok(())
        })
        .unwrap();
    }

    fn sample_session(
        clock: &HlcClock,
        project_id: &ProjectId,
        title: &str,
        harness: HarnessId,
    ) -> Session {
        let shlc = clock.tick();
        Session {
            session_id: SessionId::new_random_v7(),
            org_id: OrgId::local(),
            project_id: project_id.clone(),
            display_slug: title.to_lowercase().replace(' ', "-"),
            title: title.to_string(),
            title_hlc: shlc,
            origin_harness: harness,
            origin_conversation_id: None,
            origin_device_id: "pc-1".to_string(),
            visibility: SessionVisibility::Private,
            visibility_hlc: shlc,
            archived: false,
            archived_hlc: shlc,
            created_at: "2026-12-04T10:00:00Z".to_string(),
            updated_hlc: shlc,
        }
    }

    fn make_turn(
        clock: &HlcClock,
        session_id: SessionId,
        seq_hint: u64,
        turn_type: TurnType,
        content: String,
        parents: Vec<ContentHash>,
    ) -> TurnObject {
        let mut turn = TurnObject {
            turn_hash: ContentHash::from_bytes([0u8; 32]),
            session_id,
            parent_turn_ids: parents,
            seq_hint,
            step_index: Some(seq_hint),
            role: match turn_type {
                TurnType::ToolResult => TurnRole::Tool,
                TurnType::SystemEvent => TurnRole::System,
                _ => TurnRole::Assistant,
            },
            turn_type,
            source_harness: HarnessId::ClaudeCode,
            source_device: "pc-1".to_string(),
            model: None,
            status: TurnStatus::Completed,
            code_provenance: None,
            usage: None,
            content,
            thinking: None,
            tool_calls: vec![],
            pack_hash: None,
            dlp_redactions: 0,
            created_at: format!("2026-12-04T10:00:{:02}Z", seq_hint % 60),
            hlc: clock.tick(),
            metadata: None,
        };
        turn.turn_hash = hash_turn(&turn.hash_input()).unwrap();
        turn
    }

    #[test]
    fn migration_0003_adds_content_bytes_backfill_and_perf_indexes_idempotently() {
        let tmp = tempfile::tempdir().unwrap();
        let db_path = tmp.path().join("legacy_v2.db");

        let sid = SessionId::new_random_v7();
        let utf8_text = "你好世界 hello 🚀"; // multi-byte UTF-8: byte len > char count
        assert!(utf8_text.len() > utf8_text.chars().count());
        let preview_only = "fallback preview 预览";

        // Seed a realistic schema_version = 2 DB (pre-0003, no turns.content_bytes column).
        {
            let raw = Connection::open(&db_path).unwrap();
            raw.execute_batch(MIGRATION_0001_INITIAL_V2).unwrap();
            raw.execute_batch(MIGRATION_0002_PACKFILE_LOCATIONS).unwrap();
            raw.execute(
                "INSERT INTO schema_migrations(version, applied_at) VALUES (1, '2026-12-01T00:00:00Z')",
                [],
            )
            .unwrap();
            raw.execute(
                "INSERT INTO schema_migrations(version, applied_at) VALUES (2, '2026-12-02T00:00:00Z')",
                [],
            )
            .unwrap();
            let hlc = HlcClock::for_device("pc-1").tick().encode();
            raw.execute(
                "INSERT INTO projects(project_id, org_id, name, name_hlc, kind, harnesses_json, created_at, updated_hlc)
                 VALUES ('git-0011223344556677', 'local', 'demo', ?1, 'git', '[]', '2026-12-01T00:00:00Z', ?1)",
                params![hlc],
            )
            .unwrap();
            raw.execute(
                "INSERT INTO sessions(session_id, org_id, project_id, display_slug, title, title_hlc,
                    origin_harness, origin_device_id, visibility, visibility_hlc, archived, archived_hlc, created_at, updated_hlc)
                 VALUES (?1, 'local', 'git-0011223344556677', 'demo', 'Demo', ?2,
                    'claude-code', 'pc-1', 'private', ?2, 0, ?2, '2026-12-01T00:00:00Z', ?2)",
                params![sid.to_string(), hlc],
            )
            .unwrap();
            raw.execute(
                "INSERT INTO turns(turn_hash, session_id, seq_hint, role, turn_type, source_harness, source_device,
                    status, content_preview, content_text, dlp_redactions, created_at, hlc)
                 VALUES (?1, ?2, 1, 'user', 'message', 'claude-code', 'pc-1', 'completed', 'short', ?3, 0, '2026-12-04T01:00:00Z', ?4)",
                params![format!("{:064x}", 1), sid.to_string(), utf8_text, hlc],
            )
            .unwrap();
            raw.execute(
                "INSERT INTO turns(turn_hash, session_id, seq_hint, role, turn_type, source_harness, source_device,
                    status, content_preview, content_text, dlp_redactions, created_at, hlc)
                 VALUES (?1, ?2, 2, 'assistant', 'message', 'claude-code', 'pc-1', 'completed', ?3, NULL, 0, '2026-12-04T02:00:00Z', ?4)",
                params![format!("{:064x}", 2), sid.to_string(), preview_only, hlc],
            )
            .unwrap();
        }

        let db = V2Database::open(&db_path).unwrap();
        assert_eq!(db.schema_version().unwrap(), PERF_INDEXES_SCHEMA_VERSION);
        assert_eq!(db.schema_version().unwrap(), CURRENT_SCHEMA_VERSION);
        // Idempotent re-run succeeds cleanly
        assert_eq!(db.run_migrations().unwrap(), PERF_INDEXES_SCHEMA_VERSION);

        db.with_read_connection(|conn| {
            // Backfilled byte lengths match UTF-8 byte lengths (not char count)
            let b1: i64 = conn.query_row(
                "SELECT content_bytes FROM turns WHERE turn_hash = ?1",
                params![format!("{:064x}", 1)],
                |r| r.get(0),
            )?;
            assert_eq!(b1, utf8_text.len() as i64);

            let b2: i64 = conn.query_row(
                "SELECT content_bytes FROM turns WHERE turn_hash = ?1",
                params![format!("{:064x}", 2)],
                |r| r.get(0),
            )?;
            assert_eq!(b2, preview_only.len() as i64);

            // All performance indexes exist
            for idx_name in [
                "idx_turns_created_session_bytes",
                "idx_turns_pack_hash",
                "idx_snapshots_pack_hash",
                "idx_outbox_event_type_hlc",
                "idx_sessions_origin_harness",
                "idx_turns_session_synthesize",
            ] {
                let found: Option<String> = conn
                    .query_row(
                        "SELECT name FROM sqlite_master WHERE type='index' AND name=?1",
                        params![idx_name],
                        |r| r.get(0),
                    )
                    .optional()?;
                assert!(found.is_some(), "missing index {idx_name}");
            }

            // Heatmap range query uses the covering index without touching the turns table
            let heatmap_plan: String = conn.query_row(
                "EXPLAIN QUERY PLAN
                 SELECT created_at, session_id, content_bytes
                 FROM turns
                 WHERE created_at >= '2026-12-01T00:00:00Z'",
                [],
                |r| r.get(3),
            )?;
            assert!(
                heatmap_plan.contains("COVERING INDEX idx_turns_created_session_bytes"),
                "unexpected heatmap query plan: {heatmap_plan}"
            );

            // Synthesize query uses the partial synthesize index
            let synth_plan: String = conn.query_row(
                "EXPLAIN QUERY PLAN
                 SELECT turn_hash FROM turns
                 WHERE session_id = ?1 AND turn_type = 'synthesize'
                 ORDER BY hlc ASC, seq_hint ASC",
                params![sid.to_string()],
                |r| r.get(3),
            )?;
            assert!(
                synth_plan.contains("idx_turns_session_synthesize"),
                "unexpected synthesize query plan: {synth_plan}"
            );

            // Dedicated reader connection enforces query_only = ON and 64 MiB cache
            let query_only: i64 = conn.query_row("PRAGMA query_only", [], |r| r.get(0))?;
            assert_eq!(query_only, 1);
            let cache_size: i64 = conn.query_row("PRAGMA cache_size", [], |r| r.get(0))?;
            assert_eq!(cache_size, -65536);

            // Attempting to write on the read connection MUST fail
            assert!(conn.execute("DELETE FROM turns", []).is_err());

            Ok(())
        })
        .unwrap();

        // Writer connection pragmas
        db.with_raw_connection(|conn| {
            let cache_size: i64 = conn.query_row("PRAGMA cache_size", [], |r| r.get(0))?;
            assert_eq!(cache_size, -65536);
            let wal_auto: i64 = conn.query_row("PRAGMA wal_autocheckpoint", [], |r| r.get(0))?;
            assert_eq!(wal_auto, 1000);
            Ok(())
        })
        .unwrap();

        // Embedded SQL reference constant is non-empty and references every index
        assert!(MIGRATION_0003_PERF_INDEXES.contains("idx_turns_created_session_bytes"));
        assert!(MIGRATION_0003_PERF_INDEXES.contains("idx_sessions_origin_harness"));
    }

    #[test]
    fn insert_turn_populates_content_bytes_rehydrates_and_caps_fts5_for_tool_turns() {
        let db = V2Database::open_in_memory().unwrap();
        let clock = HlcClock::for_device("pc-1");
        let proj = sample_project(
            &clock,
            "git-aabbccddeeff0011",
            "turbo",
            vec![HarnessId::ClaudeCode],
        );
        db.upsert_project(&proj).unwrap();
        let sess = sample_session(&clock, &proj.project_id, "FTS Cap Test", HarnessId::ClaudeCode);
        db.upsert_session(&sess).unwrap();

        // 1. Giant ToolResult (> 24 KiB) with multi-byte UTF-8 characters crossing the 16 KiB boundary.
        let mut tool_content = String::from("TOOL_HEAD_NEEDLE_ALPHA ");
        while tool_content.len() < FTS_TOOL_TURN_MAX_BYTES - 1 {
            tool_content.push('汉'); // 3-byte UTF-8 char straddling 16 KiB boundary
        }
        tool_content.push_str(&"x".repeat(8 * 1024));
        tool_content.push_str(" TOOL_TAIL_NEEDLE_OMEGA");
        assert!(tool_content.len() > 24 * 1024);

        let tool_turn = make_turn(
            &clock,
            sess.session_id,
            1,
            TurnType::ToolResult,
            tool_content.clone(),
            vec![],
        );
        assert!(db.insert_turn(&tool_turn).unwrap());

        // turns.content_text is 100% lossless and turns.content_bytes stores exact full UTF-8 byte length
        let fetched_tool = db.get_turn(&tool_turn.turn_hash).unwrap().unwrap();
        assert_eq!(fetched_tool.content, tool_content);
        let stored_bytes: i64 = db
            .with_read_connection(|conn| {
                Ok(conn.query_row(
                    "SELECT content_bytes FROM turns WHERE turn_hash = ?1",
                    params![tool_turn.turn_hash.as_str()],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(stored_bytes, tool_content.len() as i64);

        // fts_turns indexes the head (<= 16 KiB) but omits the tail beyond 16 KiB
        let fts_len: i64 = db
            .with_read_connection(|conn| {
                Ok(conn.query_row(
                    "SELECT LENGTH(CAST(content_text AS BLOB)) FROM fts_turns WHERE turn_hash = ?1",
                    params![tool_turn.turn_hash.as_str()],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert!(fts_len as usize <= FTS_TOOL_TURN_MAX_BYTES + 2);
        assert_eq!(
            db.search_sessions_and_turns("TOOL_HEAD_NEEDLE_ALPHA", 10)
                .unwrap()
                .turns
                .len(),
            1
        );
        assert!(db
            .search_sessions_and_turns("TOOL_TAIL_NEEDLE_OMEGA", 10)
            .unwrap()
            .turns
            .is_empty());

        // 2. Giant Message (> 24 KiB) is indexed 100% full-length in fts_turns!
        let mut msg_content = String::from("MSG_HEAD_NEEDLE ");
        msg_content.push_str(&"a".repeat(24 * 1024));
        msg_content.push_str(" MSG_TAIL_NEEDLE_FULL");
        let msg_turn = make_turn(
            &clock,
            sess.session_id,
            2,
            TurnType::Message,
            msg_content.clone(),
            vec![tool_turn.turn_hash.clone()],
        );
        assert!(db.insert_turn(&msg_turn).unwrap());
        assert_eq!(
            db.search_sessions_and_turns("MSG_TAIL_NEEDLE_FULL", 10)
                .unwrap()
                .turns
                .len(),
            1
        );

        // 3. Rehydrating a disaggregated <<HUMA_BLOB:...>> turn updates BOTH content_bytes and capped fts_turns!
        let mut dehydrated_turn = make_turn(
            &clock,
            sess.session_id,
            3,
            TurnType::ToolCall,
            format!(
                "call prefix {}0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef{}",
                crate::disagg::TURN_BLOB_TOKEN_PREFIX,
                crate::disagg::TURN_BLOB_TOKEN_SUFFIX
            ),
            vec![msg_turn.turn_hash.clone()],
        );
        assert!(db.insert_turn(&dehydrated_turn).unwrap());
        let old_bytes: i64 = db
            .with_read_connection(|conn| {
                Ok(conn.query_row(
                    "SELECT content_bytes FROM turns WHERE turn_hash = ?1",
                    params![dehydrated_turn.turn_hash.as_str()],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(old_bytes, dehydrated_turn.content.len() as i64);

        let rehydrated_content = format!(
            "REHYDRATED_HEAD_TOKEN {} REHYDRATED_TAIL_TOKEN",
            "z".repeat(20 * 1024)
        );
        dehydrated_turn.content = rehydrated_content.clone();
        // Same turn_hash triggers rehydration branch (returns Ok(false))
        assert!(!db.insert_turn(&dehydrated_turn).unwrap());

        let new_bytes: i64 = db
            .with_read_connection(|conn| {
                Ok(conn.query_row(
                    "SELECT content_bytes FROM turns WHERE turn_hash = ?1",
                    params![dehydrated_turn.turn_hash.as_str()],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(new_bytes, rehydrated_content.len() as i64);
        assert_eq!(
            db.get_turn(&dehydrated_turn.turn_hash)
                .unwrap()
                .unwrap()
                .content,
            rehydrated_content
        );
        assert_eq!(
            db.search_sessions_and_turns("REHYDRATED_HEAD_TOKEN", 10)
                .unwrap()
                .turns
                .len(),
            1
        );
        assert!(db
            .search_sessions_and_turns("REHYDRATED_TAIL_TOKEN", 10)
            .unwrap()
            .turns
            .is_empty());
    }

    #[test]
    fn concurrent_wal_reads_never_block_behind_active_write_tx_and_track_write_generation() {
        use std::sync::{mpsc, Arc};
        use std::time::Duration;

        let tmp = tempfile::tempdir().unwrap();
        let db_path = tmp.path().join("concurrent_wal.db");
        let db = Arc::new(V2Database::open(&db_path).unwrap());
        let clock = HlcClock::for_device("pc-wal");

        assert_eq!(db.write_generation(), 0);

        let proj = sample_project(
            &clock,
            "git-1122334455667788",
            "wal-test",
            vec![HarnessId::Codex],
        );
        db.upsert_project(&proj).unwrap();
        assert_eq!(db.write_generation(), 1);

        let s1 = sample_session(&clock, &proj.project_id, "支付系统初始化", HarnessId::Codex);
        db.upsert_session(&s1).unwrap();
        assert_eq!(db.write_generation(), 2);

        // Rolled-back transaction must NOT increment write_generation
        let rollback_res: CoreResult<()> = db.with_immediate_tx(|_| {
            Err(CoreError::Database("intentional rollback".to_string()))
        });
        assert!(rollback_res.is_err());
        assert_eq!(db.write_generation(), 2);

        let s2 = sample_session(&clock, &proj.project_id, "Concurrent Writer Session", HarnessId::Codex);
        let (in_tx_tx, in_tx_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();

        let db_writer = Arc::clone(&db);
        let s2_clone = s2.clone();
        let writer_handle = std::thread::spawn(move || {
            db_writer
                .with_immediate_tx(|tx| {
                    tx.upsert_session(&s2_clone)?;
                    in_tx_tx.send(()).unwrap();
                    // Hold the SQLite IMMEDIATE write lock + writer Mutex until reader finishes!
                    release_rx
                        .recv_timeout(Duration::from_secs(5))
                        .expect("reader should finish without blocking on active write tx");
                    Ok(())
                })
                .unwrap();
        });

        // Wait until writer definitely holds the active IMMEDIATE write transaction
        in_tx_rx.recv_timeout(Duration::from_secs(5)).unwrap();

        // While writer holds the write lock, ALL read queries must complete immediately via read_conn!
        let sessions = db.list_sessions(&SessionListFilter::default()).unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].session.session_id, s1.session_id);
        assert_eq!(db.write_generation(), 2);

        // Short 2-char CJK search works on read_conn's temp fts_*_vocab tables without blocking
        let short_hits = db.search_sessions_and_turns("支付", 10).unwrap();
        assert!(!short_hits.used_fts5);
        assert_eq!(short_hits.sessions.len(), 1);

        // Release writer so it commits
        release_tx.send(()).unwrap();
        writer_handle.join().unwrap();

        assert_eq!(db.write_generation(), 3);
        let after_commit = db.list_sessions(&SessionListFilter::default()).unwrap();
        assert_eq!(after_commit.len(), 2);
        let fts_hits = db
            .search_sessions_and_turns("Concurrent Writer", 10)
            .unwrap();
        assert!(fts_hits.used_fts5);
        assert_eq!(fts_hits.sessions.len(), 1);
        assert_eq!(fts_hits.sessions[0].session_id, s2.session_id);
    }

    #[test]
    fn bulk_read_queries_match_per_entity_queries_exactly() {
        let tmp = tempfile::tempdir().unwrap();
        let db = V2Database::open(tmp.path().join("bulk.db")).unwrap();
        let clock = HlcClock::for_device("pc-bulk");

        let p1 = sample_project(&clock, "git-1000000000000001", "alpha", vec![HarnessId::Codex]);
        let p2 = sample_project(&clock, "git-2000000000000002", "beta", vec![HarnessId::ClaudeCode]);
        let p3 = sample_project(&clock, "git-3000000000000003", "empty", vec![HarnessId::Cursor]);
        db.upsert_project(&p1).unwrap();
        db.upsert_project(&p2).unwrap();
        db.upsert_project(&p3).unwrap();

        let s1 = sample_session(&clock, &p1.project_id, "S1", HarnessId::Codex);
        let s2 = sample_session(&clock, &p1.project_id, "S2", HarnessId::Codex);
        let s3 = sample_session(&clock, &p2.project_id, "S3", HarnessId::ClaudeCode);
        db.upsert_session(&s1).unwrap();
        db.upsert_session(&s2).unwrap();
        db.upsert_session(&s3).unwrap();

        // 1. count_sessions_by_project
        let counts = db.count_sessions_by_project().unwrap();
        assert_eq!(counts.get(p1.project_id.as_str()).copied(), Some(2));
        assert_eq!(counts.get(p2.project_id.as_str()).copied(), Some(1));
        assert!(!counts.contains_key(p3.project_id.as_str()));

        // 2. list_all_heads_grouped
        let make_head = |sid: SessionId, name: &str, harness: HarnessId| SessionHead {
            session_id: sid,
            head_id: HeadId::parse(format!("pc-bulk:{}:{name}", harness.as_str())).unwrap(),
            owner_device_id: "pc-bulk".to_string(),
            owner_actor_id: None,
            harness,
            source_conversation_id: Some(format!("conv-{name}")),
            head_snapshot_hash: None,
            tip_turn_hash: None,
            forked_from: None,
            status: HeadStatus::Active,
            turn_count: 1,
            artifact_count: 0,
            has_native_mirror: false,
            native_mirror_hydrated: false,
            native_mirror_redacted: false,
            last_turn_at: Some("2026-12-04T10:00:00Z".to_string()),
            updated_hlc: clock.tick(),
        };
        let h1_old = make_head(s1.session_id, "main", HarnessId::Codex);
        let h1_new = make_head(s1.session_id, "fork1", HarnessId::ClaudeCode);
        let h3 = make_head(s3.session_id, "main", HarnessId::ClaudeCode);
        db.upsert_head(&h1_old).unwrap();
        db.upsert_head(&h1_new).unwrap();
        db.upsert_head(&h3).unwrap();

        let grouped_heads = db.list_all_heads_grouped().unwrap();
        assert_eq!(
            grouped_heads.get(&s1.session_id).unwrap(),
            &db.list_heads(s1.session_id).unwrap()
        );
        assert_eq!(grouped_heads[&s1.session_id][0].head_id, h1_new.head_id);
        assert_eq!(grouped_heads[&s1.session_id][1].head_id, h1_old.head_id);
        assert_eq!(
            grouped_heads.get(&s3.session_id).unwrap(),
            &db.list_heads(s3.session_id).unwrap()
        );
        assert!(!grouped_heads.contains_key(&s2.session_id));

        // 3. list_all_active_tags_grouped (respecting Add-Wins OR-Set)
        let t1 = clock.tick();
        let t2 = clock.tick();
        let t3 = clock.tick();
        db.add_session_tag(s1.session_id, "zeta", t1).unwrap();
        db.add_session_tag(s1.session_id, "alpha", t1).unwrap();
        db.add_session_tag(s1.session_id, "removed", t1).unwrap();
        db.remove_session_tag(s1.session_id, "removed", t2).unwrap();
        db.add_session_tag(s1.session_id, "revived", t1).unwrap();
        db.remove_session_tag(s1.session_id, "revived", t2).unwrap();
        db.add_session_tag(s1.session_id, "revived", t3).unwrap();
        // Exact HLC tie -> Add-Wins
        db.add_session_tag(s3.session_id, "tie", t2).unwrap();
        db.remove_session_tag(s3.session_id, "tie", t2).unwrap();
        // Fully removed session should not appear
        db.add_session_tag(s2.session_id, "gone", t1).unwrap();
        db.remove_session_tag(s2.session_id, "gone", t2).unwrap();

        let grouped_tags = db.list_all_active_tags_grouped().unwrap();
        assert_eq!(
            grouped_tags.get(&s1.session_id).unwrap(),
            &vec!["alpha".to_string(), "revived".to_string(), "zeta".to_string()]
        );
        assert_eq!(
            grouped_tags.get(&s1.session_id).unwrap(),
            &db.list_active_session_tags(s1.session_id).unwrap()
        );
        assert_eq!(
            grouped_tags.get(&s3.session_id).unwrap(),
            &vec!["tie".to_string()]
        );
        assert!(!grouped_tags.contains_key(&s2.session_id));

        // 4. sum_dlp_redactions_by_session (including match_count = 0 -> MAX(0, 1) = 1)
        let make_dlp = |sid: SessionId, head_id: &HeadId, match_count: u32| DlpAuditEvent {
            id: None,
            session_id: sid,
            head_id: head_id.clone(),
            target_kind: DlpTargetKind::Turn,
            target_ref: "turn-ref".to_string(),
            rule_id: "aws_key".to_string(),
            action_taken: DlpActionTaken::Redacted,
            match_count,
            created_at: "2026-12-04T10:00:00Z".to_string(),
        };
        db.insert_dlp_audit_event(&make_dlp(s1.session_id, &h1_old.head_id, 3))
            .unwrap();
        db.insert_dlp_audit_event(&make_dlp(s1.session_id, &h1_new.head_id, 0))
            .unwrap();
        db.insert_dlp_audit_event(&make_dlp(s3.session_id, &h3.head_id, 5))
            .unwrap();

        let dlp_sums = db.sum_dlp_redactions_by_session().unwrap();
        assert_eq!(dlp_sums.get(&s1.session_id).copied(), Some(4)); // 3 + MAX(0, 1)
        assert_eq!(dlp_sums.get(&s3.session_id).copied(), Some(5));
        assert!(!dlp_sums.contains_key(&s2.session_id));

        // 5. list_all_bindings_map
        let b1 = LocalHeadBinding {
            harness: HarnessId::Codex,
            source_conversation_id: "conv-main".to_string(),
            session_id: s1.session_id,
            head_id: h1_old.head_id.clone(),
            bound_project_id: p1.project_id.clone(),
            last_ingested_mtime_ms: Some(1_700_000_000_000),
            last_ingested_turn_cnt: 4,
            bound_at: "2026-12-04T10:00:00Z".to_string(),
        };
        let b3 = LocalHeadBinding {
            harness: HarnessId::ClaudeCode,
            source_conversation_id: "conv-s3".to_string(),
            session_id: s3.session_id,
            head_id: h3.head_id.clone(),
            bound_project_id: p2.project_id.clone(),
            last_ingested_mtime_ms: None,
            last_ingested_turn_cnt: 1,
            bound_at: "2026-12-04T10:01:00Z".to_string(),
        };
        db.upsert_binding(&b1).unwrap();
        db.upsert_binding(&b3).unwrap();

        let bindings_map = db.list_all_bindings_map().unwrap();
        assert_eq!(bindings_map.len(), 2);
        assert_eq!(
            bindings_map.get(&(HarnessId::Codex, "conv-main".to_string())),
            Some(&b1)
        );
        assert_eq!(
            bindings_map.get(&(HarnessId::ClaudeCode, "conv-s3".to_string())),
            Some(&b3)
        );

        // 6. list_synthesize_turns_for_session
        let t_msg1 = make_turn(
            &clock,
            s1.session_id,
            1,
            TurnType::Message,
            "Branch A work".to_string(),
            vec![],
        );
        let t_msg2 = make_turn(
            &clock,
            s1.session_id,
            2,
            TurnType::Message,
            "Branch B work".to_string(),
            vec![],
        );
        let t_tool = make_turn(
            &clock,
            s1.session_id,
            3,
            TurnType::ToolResult,
            "Tool log".to_string(),
            vec![t_msg2.turn_hash.clone()],
        );
        let t_synth = make_turn(
            &clock,
            s1.session_id,
            4,
            TurnType::Synthesize,
            "Synthesized A + B".to_string(),
            vec![t_msg1.turn_hash.clone(), t_msg2.turn_hash.clone()],
        );
        let t_other_synth = make_turn(
            &clock,
            s3.session_id,
            1,
            TurnType::Synthesize,
            "Other session synth".to_string(),
            vec![],
        );
        for t in [&t_msg1, &t_msg2, &t_tool, &t_synth, &t_other_synth] {
            db.insert_turn(t).unwrap();
        }

        let synth_turns = db.list_synthesize_turns_for_session(s1.session_id).unwrap();
        assert_eq!(synth_turns.len(), 1);
        assert_eq!(synth_turns[0].turn_hash, t_synth.turn_hash);
        assert_eq!(synth_turns[0].turn_type, TurnType::Synthesize);
        assert_eq!(
            synth_turns[0].parent_turn_ids,
            vec![t_msg1.turn_hash.clone(), t_msg2.turn_hash.clone()]
        );
        assert!(db
            .list_synthesize_turns_for_session(s2.session_id)
            .unwrap()
            .is_empty());
    }
}
