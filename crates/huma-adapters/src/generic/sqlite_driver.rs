use crate::error::{AdapterError, AdapterResult};
use crate::generic::message_parser::build_turns_from_generic_records;
use crate::generic::utils::{
    append_path_suffix, derive_session_title, filter_turns_since_step, normalize_timestamp,
    now_iso, parse_timestamp_ms, paths_match_project, safe_stat_mtime_iso, safe_stat_mtime_ms,
    synthesize_markdown_context,
};
use crate::types::{
    AdapterEnv, ExportOptions, ExportedSession, ListFilter, LiveSessionSummary,
};
use huma_core::ids::HarnessId;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Map, Value};
use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::time::Duration;
use tempfile::TempDir;

/// Standard 16-byte SQLite 3 header magic (`"SQLite format 3\0"`).
pub const SQLITE_HEADER_MAGIC: &[u8; 16] = b"SQLite format 3\0";

/// Returns `true` when `bytes` starts with the SQLite 3 magic header and is at least 100 bytes.
pub fn is_valid_sqlite_bytes(bytes: &[u8]) -> bool {
    bytes.len() >= 100 && bytes.starts_with(SQLITE_HEADER_MAGIC)
}

/// Removes SQLite `-wal` and `-shm` sidecar files next to `db_path` if present.
pub fn remove_sqlite_sidecars(db_path: &Path) {
    for suffix in ["-wal", "-shm"] {
        let sidecar = append_path_suffix(db_path, suffix);
        let _ = fs::remove_file(sidecar);
    }
}

/// Opens a third-party SQLite database strictly read-only with `busy_timeout`, automatically
/// falling back to copying `.db` + `-wal` + `-shm` into an isolated [`tempfile::TempDir`]
/// when the live DB is locked or WAL-without-SHM prevents in-place read-only access.
///
/// NEVER locks or mutates the live running AI agent's SQLite files.
pub fn open_readonly_with_wal_fallback<T, F>(db_path: &Path, mut f: F) -> AdapterResult<T>
where
    F: FnMut(&Connection) -> AdapterResult<T>,
{
    if !db_path.is_file() {
        return Err(AdapterError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("SQLite database not found: {}", db_path.display()),
        )));
    }

    // Attempt 1: direct strict read-only open with busy_timeout
    let direct_attempt = (|| -> AdapterResult<T> {
        let conn = Connection::open_with_flags(
            db_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        let _ = conn.busy_timeout(Duration::from_millis(2000));
        f(&conn)
    })();

    if direct_attempt.is_ok() {
        return direct_attempt;
    }

    // Attempt 2: isolated TempDir snapshot copy (+ -wal / -shm sidecars)
    let tmp_dir = TempDir::new()?;
    let dst_db = tmp_dir.path().join("snapshot.sqlite");
    fs::copy(db_path, &dst_db)?;
    for suffix in ["-wal", "-shm"] {
        let src_sidecar = append_path_suffix(db_path, suffix);
        if src_sidecar.is_file() {
            let dst_sidecar = append_path_suffix(&dst_db, suffix);
            let _ = fs::copy(&src_sidecar, &dst_sidecar);
        }
    }

    // Open snapshot RW on our private temp copy so SQLite can recover an uncheckpointed WAL even
    // when `-shm` was missing or stale, without ever touching the source directory!
    let conn = Connection::open_with_flags(
        &dst_db,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let _ = conn.busy_timeout(Duration::from_millis(2000));
    f(&conn)
}

/// Runs a read-only SQLite query with WAL fallback, returning `fallback` if the file is missing,
/// corrupt, or schema-incompatible so listing/exporting never crashes on damaged DBs.
pub fn with_readonly_sqlite_or_default<T, F>(db_path: &Path, fallback: T, f: F) -> T
where
    F: FnMut(&Connection) -> AdapterResult<T>,
{
    open_readonly_with_wal_fallback(db_path, f).unwrap_or(fallback)
}

/// Safely snapshots a live SQLite database (including uncommitted `-wal`/`-shm` pages) inside an
/// isolated [`tempfile::TempDir`] without mutating or locking the source directory, compacting it
/// into a standalone single-file SQLite database via `VACUUM INTO` (with `wal_checkpoint(TRUNCATE)`
/// and `journal_mode=DELETE` fallback) and validating the `SQLite format 3\0` header plus a live
/// `SELECT count(*) FROM sqlite_master` integrity check.
pub fn snapshot_sqlite_db_bytes(db_path: &Path) -> AdapterResult<Vec<u8>> {
    if !db_path.is_file() {
        return Err(AdapterError::Other(format!(
            "SQLite conversation database not found at \"{}\"",
            db_path.display()
        )));
    }

    let tmp_dir = TempDir::new()?;
    let staged_db = tmp_dir.path().join("conversation.db");
    fs::copy(db_path, &staged_db)?;
    for suffix in ["-wal", "-shm"] {
        let src_sidecar = append_path_suffix(db_path, suffix);
        if src_sidecar.is_file() {
            let dst_sidecar = append_path_suffix(&staged_db, suffix);
            let _ = fs::copy(&src_sidecar, &dst_sidecar);
        }
    }

    let clean_db = tmp_dir.path().join("clean.db");
    let output_path;

    {
        let conn = Connection::open_with_flags(
            &staged_db,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        let _ = conn.busy_timeout(Duration::from_millis(3000));

        let clean_str = clean_db.to_string_lossy().into_owned();
        if conn.execute("VACUUM INTO ?1", [&clean_str]).is_ok() && clean_db.is_file() {
            output_path = clean_db.clone();
        } else {
            let _ = fs::remove_file(&clean_db);
            let _ = conn.execute_batch(
                "PRAGMA wal_checkpoint(TRUNCATE); PRAGMA journal_mode = DELETE;",
            );
            output_path = staged_db.clone();
        }
    }

    if !output_path.is_file() {
        return Err(AdapterError::Other(format!(
            "SQLite snapshot output missing for \"{}\"",
            db_path.display()
        )));
    }

    let bytes = fs::read(&output_path)?;
    if !is_valid_sqlite_bytes(&bytes) {
        return Err(AdapterError::Other(format!(
            "SQLite snapshot for \"{}\" is empty or not a valid SQLite 3 database",
            db_path.display()
        )));
    }

    // Verify clean standalone DB parses `sqlite_master` without needing any WAL sidecars
    {
        let verify_conn = Connection::open_with_flags(
            &output_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        let _count: i64 =
            verify_conn.query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get(0))?;
    }

    Ok(bytes)
}

/// Fallible wrapper returning `None` when `snapshot_sqlite_db_bytes` fails.
pub fn try_snapshot_sqlite_db_bytes(db_path: &Path) -> Option<Vec<u8>> {
    snapshot_sqlite_db_bytes(db_path).ok()
}

/// Compares an on-disk SQLite DB (which may have live `-wal` pages) against a clean target byte slice.
pub fn sqlite_db_content_equals(existing_db_path: &Path, target_clean_bytes: &[u8]) -> bool {
    if !existing_db_path.is_file() {
        return false;
    }

    let wal_path = append_path_suffix(existing_db_path, "-wal");
    let has_non_empty_wal = fs::metadata(&wal_path)
        .map(|m| m.is_file() && m.len() > 0)
        .unwrap_or(false);

    if !has_non_empty_wal {
        if let Ok(raw) = fs::read(existing_db_path) {
            if raw == target_clean_bytes {
                return true;
            }
        }
    }

    try_snapshot_sqlite_db_bytes(existing_db_path)
        .map(|clean| clean == target_clean_bytes)
        .unwrap_or(false)
}

/// Lists all table and view names in an open SQLite connection.
pub fn list_sqlite_tables(conn: &Connection) -> HashSet<String> {
    let mut out = HashSet::new();
    let Ok(mut stmt) =
        conn.prepare("SELECT name FROM sqlite_master WHERE type IN ('table', 'view')")
    else {
        return out;
    };
    let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(0)) else {
        return out;
    };
    for name in rows.flatten() {
        out.insert(name);
    }
    out
}

/// Validates a safe ASCII SQL identifier (`^[A-Za-z_][A-Za-z0-9_]*$`).
pub fn is_safe_sql_ident(ident: &str) -> bool {
    let mut bytes = ident.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return false;
    }
    bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Lists all column names of `table_name` via `PRAGMA table_info`.
pub fn list_sqlite_columns(conn: &Connection, table_name: &str) -> HashSet<String> {
    let mut out = HashSet::new();
    if !is_safe_sql_ident(table_name) {
        return out;
    }
    let sql = format!("PRAGMA table_info({table_name})");
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return out;
    };
    let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(1)) else {
        return out;
    };
    for name in rows.flatten() {
        out.insert(name);
    }
    out
}

/// Reads a single SQLite column dynamically as a `serde_json::Value`.
pub fn sql_value_to_json(val: rusqlite::types::ValueRef<'_>) -> Value {
    match val {
        rusqlite::types::ValueRef::Null => Value::Null,
        rusqlite::types::ValueRef::Integer(i) => Value::from(i),
        rusqlite::types::ValueRef::Real(f) => serde_json::Number::from_f64(f)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        rusqlite::types::ValueRef::Text(bytes) => {
            Value::String(String::from_utf8_lossy(bytes).into_owned())
        }
        rusqlite::types::ValueRef::Blob(bytes) => {
            Value::String(String::from_utf8_lossy(bytes).into_owned())
        }
    }
}

// ---------------------------------------------------------------------------
// Declarative SqliteSessionDriver (for Tier 1 Group B & Tier 2 Adapters)
// ---------------------------------------------------------------------------

/// Declarative schema configuration for [`SqliteSessionDriver`], enabling reusable table/column
/// probing across heterogeneous SQLite-backed AI agent databases.
#[derive(Debug, Clone)]
pub struct SqliteDriverConfig {
    pub harness: HarnessId,
    pub display_name: &'static str,
    pub session_tables: Vec<&'static str>,
    pub message_tables: Vec<&'static str>,
    pub session_id_cols: Vec<&'static str>,
    pub title_cols: Vec<&'static str>,
    pub cwd_cols: Vec<&'static str>,
    pub parent_id_cols: Vec<&'static str>,
    pub created_at_cols: Vec<&'static str>,
    pub updated_at_cols: Vec<&'static str>,
    pub msg_session_fk_cols: Vec<&'static str>,
    pub msg_role_cols: Vec<&'static str>,
    pub msg_content_cols: Vec<&'static str>,
    pub msg_thinking_cols: Vec<&'static str>,
    pub msg_tool_calls_cols: Vec<&'static str>,
    pub msg_model_cols: Vec<&'static str>,
    pub msg_data_json_cols: Vec<&'static str>,
    pub msg_timestamp_cols: Vec<&'static str>,
    pub msg_order_cols: Vec<&'static str>,
}

impl SqliteDriverConfig {
    /// Returns a sensible default column-probing configuration for standard `sessions`/`messages` schemas.
    pub fn standard(harness: HarnessId, display_name: &'static str) -> Self {
        Self {
            harness,
            display_name,
            session_tables: vec!["sessions", "session", "session_v2", "conversations"],
            message_tables: vec!["messages", "message", "session_message", "turns"],
            session_id_cols: vec!["id", "session_id", "conversation_id"],
            title_cols: vec!["title", "name", "summary"],
            cwd_cols: vec!["directory", "cwd", "workspace_path", "project_path", "path"],
            parent_id_cols: vec!["parent_id", "parent_session_id", "parent_conversation_id"],
            created_at_cols: vec!["time_created", "created_at", "createdAt", "timestamp"],
            updated_at_cols: vec!["time_updated", "updated_at", "updatedAt", "last_modified_time"],
            msg_session_fk_cols: vec!["session_id", "conversation_id", "sessionId"],
            msg_role_cols: vec!["role", "sender", "author", "type"],
            msg_content_cols: vec!["content", "text", "body", "parts"],
            msg_thinking_cols: vec!["thinking", "reasoning", "reasoning_content"],
            msg_tool_calls_cols: vec!["tool_calls", "toolCalls"],
            msg_model_cols: vec!["model", "model_id", "modelId"],
            msg_data_json_cols: vec!["data", "payload", "metadata"],
            msg_timestamp_cols: vec!["time_created", "created_at", "timestamp", "createdAt"],
            msg_order_cols: vec!["seq", "sequence", "time_created", "created_at", "rowid"],
        }
    }
}

fn pick_first_present<'a>(available: &HashSet<String>, candidates: &[&'a str]) -> Option<&'a str> {
    candidates
        .iter()
        .copied()
        .find(|c| is_safe_sql_ident(c) && available.contains(*c))
}

/// Reusable declarative SQLite session driver supporting read-only WAL-safe listing & export.
#[derive(Debug, Clone)]
pub struct SqliteSessionDriver {
    pub config: SqliteDriverConfig,
}

impl SqliteSessionDriver {
    pub fn new(config: SqliteDriverConfig) -> Self {
        Self { config }
    }

    pub fn list_sessions(
        &self,
        db_path: &Path,
        env: &AdapterEnv,
        filter: &ListFilter,
    ) -> Vec<LiveSessionSummary> {
        if env.is_tcc_protected(db_path) {
            return Vec::new();
        }
        let mtime_ms = safe_stat_mtime_ms(db_path);
        let fallback_iso = safe_stat_mtime_iso(db_path);
        let cfg = &self.config;

        with_readonly_sqlite_or_default(db_path, Vec::new(), |conn| {
            let tables = list_sqlite_tables(conn);
            let Some(session_table) = pick_first_present(&tables, &cfg.session_tables) else {
                return Ok(Vec::new());
            };
            let cols = list_sqlite_columns(conn, session_table);
            let Some(id_col) = pick_first_present(&cols, &cfg.session_id_cols) else {
                return Ok(Vec::new());
            };
            let title_col = pick_first_present(&cols, &cfg.title_cols);
            let cwd_col = pick_first_present(&cols, &cfg.cwd_cols);
            let parent_col = pick_first_present(&cols, &cfg.parent_id_cols);
            let updated_col = pick_first_present(&cols, &cfg.updated_at_cols)
                .or_else(|| pick_first_present(&cols, &cfg.created_at_cols));

            let mut select_cols = vec![id_col];
            if let Some(c) = title_col {
                if !select_cols.contains(&c) {
                    select_cols.push(c);
                }
            }
            if let Some(c) = cwd_col {
                if !select_cols.contains(&c) {
                    select_cols.push(c);
                }
            }
            if let Some(c) = parent_col {
                if !select_cols.contains(&c) {
                    select_cols.push(c);
                }
            }
            if let Some(c) = updated_col {
                if !select_cols.contains(&c) {
                    select_cols.push(c);
                }
            }

            let order_clause = updated_col
                .map(|c| format!(" ORDER BY {c} DESC"))
                .unwrap_or_default();
            let sql = format!(
                "SELECT {} FROM {session_table}{order_clause}",
                select_cols.join(", ")
            );
            let mut stmt = conn.prepare(&sql)?;
            let mut rows = stmt.query([])?;
            let mut summaries = Vec::new();

            while let Some(row) = rows.next()? {
                let mut map = Map::new();
                for (i, col_name) in select_cols.iter().enumerate() {
                    if let Ok(v) = row.get_ref(i) {
                        map.insert((*col_name).to_string(), sql_value_to_json(v));
                    }
                }
                let conv_id = match map.get(id_col) {
                    Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
                    Some(Value::Number(n)) => n.to_string(),
                    _ => continue,
                };
                let parent_id = parent_col
                    .and_then(|c| map.get(c))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
                if !filter.include_subagents && parent_id.is_some() {
                    continue;
                }

                let cwd = cwd_col
                    .and_then(|c| map.get(c))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
                if let Some(ref target_proj) = filter.project_path {
                    let Some(ref cand) = cwd else {
                        continue;
                    };
                    if !paths_match_project(env, cand, target_proj) {
                        continue;
                    }
                }

                let updated_at = updated_col
                    .and_then(|c| map.get(c))
                    .and_then(normalize_timestamp)
                    .unwrap_or_else(|| fallback_iso.clone());
                let row_mtime_ms = parse_timestamp_ms(&updated_at).or(mtime_ms);
                if let (Some(cutoff), Some(actual)) = (filter.modified_after_ms, row_mtime_ms) {
                    if actual < cutoff {
                        continue;
                    }
                }

                let raw_title = title_col
                    .and_then(|c| map.get(c))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let title = derive_session_title(&[raw_title], cfg.display_name, &conv_id);

                summaries.push(LiveSessionSummary {
                    harness: cfg.harness,
                    conversation_id: conv_id,
                    title,
                    workspace_paths: cwd.iter().cloned().collect(),
                    project_path: cwd,
                    updated_at,
                    updated_mtime_ms: row_mtime_ms,
                    step_count: None,
                    status: None,
                    harness_project_id: None,
                    parent_conversation_id: parent_id,
                    has_transcript: true,
                    has_native_store: true,
                });
            }

            summaries.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
            if let Some(limit) = filter.limit.filter(|&l| l > 0) {
                summaries.truncate(limit);
            }
            Ok(summaries)
        })
    }

    pub fn export_session(
        &self,
        db_path: &Path,
        conversation_id: &str,
        opts: &ExportOptions,
    ) -> AdapterResult<ExportedSession> {
        let env = opts.effective_env();
        if env.is_tcc_protected(db_path) {
            return Err(AdapterError::TccProtectedPath {
                path: db_path.display().to_string(),
            });
        }
        let cfg = &self.config;
        let fallback_iso = safe_stat_mtime_iso(db_path);

        open_readonly_with_wal_fallback(db_path, |conn| {
            let tables = list_sqlite_tables(conn);
            let Some(session_table) = pick_first_present(&tables, &cfg.session_tables) else {
                return Err(AdapterError::ConversationNotFound {
                    harness: cfg.harness,
                    conversation_id: conversation_id.to_string(),
                });
            };
            let s_cols = list_sqlite_columns(conn, session_table);
            let Some(id_col) = pick_first_present(&s_cols, &cfg.session_id_cols) else {
                return Err(AdapterError::ConversationNotFound {
                    harness: cfg.harness,
                    conversation_id: conversation_id.to_string(),
                });
            };

            let title_col = pick_first_present(&s_cols, &cfg.title_cols);
            let cwd_col = pick_first_present(&s_cols, &cfg.cwd_cols);
            let created_col = pick_first_present(&s_cols, &cfg.created_at_cols);
            let updated_col = pick_first_present(&s_cols, &cfg.updated_at_cols);

            let mut s_select = vec![id_col];
            for col in [title_col, cwd_col, created_col, updated_col]
                .into_iter()
                .flatten()
            {
                if !s_select.contains(&col) {
                    s_select.push(col);
                }
            }

            let s_sql = format!(
                "SELECT {} FROM {session_table} WHERE {id_col} = ?1 LIMIT 1",
                s_select.join(", ")
            );
            let mut s_stmt = conn.prepare(&s_sql)?;
            let mut s_rows = s_stmt.query([conversation_id])?;
            let Some(s_row) = s_rows.next()? else {
                return Err(AdapterError::ConversationNotFound {
                    harness: cfg.harness,
                    conversation_id: conversation_id.to_string(),
                });
            };

            let mut s_map = Map::new();
            for (i, col_name) in s_select.iter().enumerate() {
                if let Ok(v) = s_row.get_ref(i) {
                    s_map.insert((*col_name).to_string(), sql_value_to_json(v));
                }
            }

            let explicit_title = title_col
                .and_then(|c| s_map.get(c))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let cwd = cwd_col
                .and_then(|c| s_map.get(c))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let meta_created = created_col
                .and_then(|c| s_map.get(c))
                .and_then(normalize_timestamp);
            let meta_updated = updated_col
                .and_then(|c| s_map.get(c))
                .and_then(normalize_timestamp);

            // Probe message rows
            let mut records: Vec<Value> = Vec::new();
            if let Some(msg_table) = pick_first_present(&tables, &cfg.message_tables) {
                let m_cols = list_sqlite_columns(conn, msg_table);
                if let Some(fk_col) = pick_first_present(&m_cols, &cfg.msg_session_fk_cols) {
                    let role_col = pick_first_present(&m_cols, &cfg.msg_role_cols);
                    let content_col = pick_first_present(&m_cols, &cfg.msg_content_cols);
                    let thinking_col = pick_first_present(&m_cols, &cfg.msg_thinking_cols);
                    let tc_col = pick_first_present(&m_cols, &cfg.msg_tool_calls_cols);
                    let model_col = pick_first_present(&m_cols, &cfg.msg_model_cols);
                    let data_col = pick_first_present(&m_cols, &cfg.msg_data_json_cols);
                    let ts_col = pick_first_present(&m_cols, &cfg.msg_timestamp_cols);
                    let order_col = cfg
                        .msg_order_cols
                        .iter()
                        .copied()
                        .find(|&c| c == "rowid" || m_cols.contains(c))
                        .unwrap_or("rowid");

                    let mut m_select: Vec<&str> = Vec::new();
                    for col in [
                        role_col,
                        content_col,
                        thinking_col,
                        tc_col,
                        model_col,
                        data_col,
                        ts_col,
                    ]
                    .into_iter()
                    .flatten()
                    {
                        if !m_select.contains(&col) {
                            m_select.push(col);
                        }
                    }

                    if !m_select.is_empty() {
                        let m_sql = format!(
                            "SELECT {} FROM {msg_table} WHERE {fk_col} = ?1 ORDER BY {order_col} ASC",
                            m_select.join(", ")
                        );
                        let mut m_stmt = conn.prepare(&m_sql)?;
                        let mut m_rows = m_stmt.query([conversation_id])?;
                        while let Some(m_row) = m_rows.next()? {
                            let mut rec = Map::new();
                            for (i, col_name) in m_select.iter().enumerate() {
                                if let Ok(v) = m_row.get_ref(i) {
                                    rec.insert((*col_name).to_string(), sql_value_to_json(v));
                                }
                            }
                            let mut merged = Map::new();
                            if let Some(dc) = data_col {
                                if let Some(Value::String(raw_json)) = rec.get(dc) {
                                    if let Ok(Value::Object(obj)) =
                                        serde_json::from_str::<Value>(raw_json)
                                    {
                                        merged.extend(obj);
                                    }
                                }
                            }
                            if let Some(rc) = role_col {
                                if !merged.contains_key("role") {
                                    if let Some(v) = rec.get(rc) {
                                        merged.insert("role".to_string(), v.clone());
                                    }
                                }
                            }
                            if let Some(cc) = content_col {
                                if !merged.contains_key("content") {
                                    if let Some(v) = rec.get(cc) {
                                        let parsed = if let Some(s) = v.as_str() {
                                            let tr = s.trim();
                                            if tr.starts_with('[') || tr.starts_with('{') {
                                                serde_json::from_str::<Value>(tr)
                                                    .unwrap_or_else(|_| v.clone())
                                            } else {
                                                v.clone()
                                            }
                                        } else {
                                            v.clone()
                                        };
                                        merged.insert("content".to_string(), parsed);
                                    }
                                }
                            }
                            if let Some(thc) = thinking_col {
                                if !merged.contains_key("thinking") {
                                    if let Some(v) = rec.get(thc) {
                                        merged.insert("thinking".to_string(), v.clone());
                                    }
                                }
                            }
                            if let Some(tcc) = tc_col {
                                if !merged.contains_key("tool_calls") {
                                    if let Some(v) = rec.get(tcc) {
                                        merged.insert("tool_calls".to_string(), v.clone());
                                    }
                                }
                            }
                            if let Some(mc) = model_col {
                                if !merged.contains_key("model") {
                                    if let Some(v) = rec.get(mc) {
                                        merged.insert("model".to_string(), v.clone());
                                    }
                                }
                            }
                            if let Some(tsc) = ts_col {
                                if !merged.contains_key("timestamp") {
                                    if let Some(v) = rec.get(tsc) {
                                        merged.insert("timestamp".to_string(), v.clone());
                                    }
                                }
                            }
                            records.push(Value::Object(merged));
                        }
                    }
                }
            }

            let parsed = build_turns_from_generic_records(cfg.harness, &records, opts);
            let title = derive_session_title(
                &[explicit_title.as_deref(), parsed.first_user_text.as_deref()],
                cfg.display_name,
                conversation_id,
            );
            let turns = filter_turns_since_step(parsed.turns, opts.since_step_index);
            let context_md = synthesize_markdown_context(
                cfg.harness,
                &title,
                conversation_id,
                cwd.as_deref(),
                &parsed.models_used,
                &turns,
            );
            let created_at = meta_created
                .or(parsed.first_timestamp)
                .unwrap_or_else(now_iso);
            let updated_at = meta_updated
                .or(parsed.last_timestamp)
                .unwrap_or(fallback_iso.clone());
            let metadata = if parsed.models_used.is_empty() {
                None
            } else {
                Some(serde_json::json!({ "modelsUsed": parsed.models_used }))
            };

            Ok(ExportedSession {
                harness: cfg.harness,
                conversation_id: conversation_id.to_string(),
                title,
                workspace_paths: cwd.iter().cloned().collect(),
                project_path: cwd,
                code_commit_sha: None,
                code_branch: None,
                tags: vec![cfg.harness.as_str().to_string()],
                created_at,
                updated_at,
                turns,
                artifacts: Vec::new(),
                context_markdown: Some(context_md),
                metadata,
            })
        })
    }
}
