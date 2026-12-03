//! Tier 2 Adapter #13: Secondary Session-Backed Apps (`dim`, `liveagent`, `alma`, `openmausbot`, `catpaw`).
//!
//! Includes a flexible strictly-read-only WAL-safe SQLite session reader supporting:
//! 1. Session table + separate message table (`sessions`/`agent_sessions`/`threads`/`chat_threads`/`t_conversations` + `messages`)
//! 2. Session table with embedded JSON `messages`/`history`/`data`/`content`/`payload`/`state` column (`catpaw`)
//! 3. Flat message table grouped by `session_id`/`thread_id`/`chat_id`/`conversation_id`/`bot_id` (`openmausbot`,
//!    mapping `inbound`/`incoming` -> `user` and `outbound`/`outgoing` -> `assistant`)
//!
//! Plus JSONL session reader for `liveagent`.

use crate::error::{AdapterError, AdapterResult};
use crate::generic::handoff::create_handoff_restore;
use crate::generic::jsonl_driver::should_skip_by_mtime;
use crate::generic::message_parser::build_turns_from_generic_records;
use crate::generic::sqlite_driver::{
    is_safe_sql_ident, list_sqlite_columns, list_sqlite_tables, sql_value_to_json,
    with_readonly_sqlite_or_default,
};
use crate::generic::utils::{
    derive_session_title, filter_turns_since_step, find_binary, find_mac_app, normalize_timestamp,
    parse_timestamp_ms, paths_match_project, resolve_app_data_dirs, resolve_path_lexical,
    safe_stat_mtime_iso, safe_stat_mtime_ms, synthesize_markdown_context, walk_files,
};
use crate::types::{
    AdapterEnv, ExportOptions, ExportedSession, ExportedTurn, HarnessAdapter, HarnessDetection,
    HydratedHeadSnapshot, ListFilter, LiveSessionSummary, RestoreOptions, RestoreResult,
};
use huma_core::ids::HarnessId;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
struct ParsedSecondarySession {
    session_id: String,
    cwd: Option<String>,
    title: String,
    turns: Vec<ExportedTurn>,
    models_used: Vec<String>,
    first_timestamp: String,
    last_timestamp: String,
    source_path: PathBuf,
    from_sqlite: bool,
}

fn parse_json_value_if_string(val: Value) -> Value {
    if let Value::String(ref s) = val {
        let trimmed = s.trim();
        if trimmed.starts_with('[') || trimmed.starts_with('{') {
            if let Ok(parsed) = serde_json::from_str::<Value>(trimmed) {
                return parsed;
            }
        }
    }
    val
}

fn extract_records_from_json_blob(raw: Value) -> Vec<Value> {
    let parsed = parse_json_value_if_string(raw);
    match parsed {
        Value::Array(items) => items.into_iter().filter(Value::is_object).collect(),
        Value::Object(obj) => {
            for key in ["messages", "history", "turns", "items", "conversation"] {
                if let Some(Value::Array(items)) = obj.get(key) {
                    return items.iter().filter(|v| v.is_object()).cloned().collect();
                }
            }
            Vec::new()
        }
        _ => Vec::new(),
    }
}

fn pick_col(cols: &HashSet<String>, candidates: &[&str], alias: &str) -> String {
    for c in candidates {
        if is_safe_sql_ident(c) && cols.contains(*c) {
            return format!("{c} AS {alias}");
        }
    }
    format!("NULL AS {alias}")
}

fn json_opt_trimmed(val: Option<Value>) -> Option<String> {
    match val {
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        }
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    }
}

fn read_flexible_sqlite_sessions(
    harness: HarnessId,
    display_name: &str,
    db_path: &Path,
    session_table_candidates: &[&str],
    message_table_candidates: &[&str],
    opts: &ExportOptions,
) -> Vec<ParsedSecondarySession> {
    with_readonly_sqlite_or_default(db_path, Vec::new(), |conn| {
        let tables = list_sqlite_tables(conn);
        let sess_table = session_table_candidates
            .iter()
            .copied()
            .find(|t| is_safe_sql_ident(t) && tables.contains(*t));
        let msg_table = message_table_candidates
            .iter()
            .copied()
            .find(|t| is_safe_sql_ident(t) && tables.contains(*t));

        let mtime_iso = safe_stat_mtime_iso(db_path);
        let mut results = Vec::new();

        if let Some(st) = sess_table {
            let s_cols = list_sqlite_columns(conn, st);
            let id_col = ["id", "session_id", "thread_id", "conversation_id", "conv_id"]
                .iter()
                .copied()
                .find(|c| s_cols.contains(*c));

            if let Some(id_c) = id_col {
                let s_sql = format!(
                    "SELECT
                        {id_c} AS id,
                        {},
                        {},
                        {},
                        {},
                        {},
                        {}
                     FROM {st}",
                    pick_col(
                        &s_cols,
                        &["title", "name", "subject", "summary", "conv_title"],
                        "title"
                    ),
                    pick_col(
                        &s_cols,
                        &["cwd", "working_dir", "workspace_path", "project_path", "directory"],
                        "cwd"
                    ),
                    pick_col(&s_cols, &["model", "model_id", "model_name"], "model"),
                    pick_col(
                        &s_cols,
                        &["created_at", "started_at", "create_time", "timestamp"],
                        "created_at"
                    ),
                    pick_col(
                        &s_cols,
                        &["updated_at", "last_active_at", "update_time", "modified_at"],
                        "updated_at"
                    ),
                    pick_col(
                        &s_cols,
                        &["messages", "history", "data", "content", "payload", "state"],
                        "payload"
                    ),
                );

                let m_cols = msg_table
                    .map(|mt| list_sqlite_columns(conn, mt))
                    .unwrap_or_default();
                let fk_col = msg_table.and_then(|_| {
                    ["session_id", "thread_id", "conversation_id", "conv_id", "chat_id"]
                        .iter()
                        .copied()
                        .find(|c| m_cols.contains(*c))
                });
                let m_order = if m_cols.contains("seq") {
                    "seq ASC, rowid ASC"
                } else if m_cols.contains("created_at") {
                    "created_at ASC, rowid ASC"
                } else if m_cols.contains("timestamp") {
                    "timestamp ASC, rowid ASC"
                } else {
                    "rowid ASC"
                };

                let mut s_stmt = conn.prepare(&s_sql)?;
                let mut s_rows = s_stmt.query([])?;

                while let Some(row) = s_rows.next()? {
                    let Some(sid) = json_opt_trimmed(row.get_ref(0).ok().map(sql_value_to_json))
                    else {
                        continue;
                    };
                    let title_col = json_opt_trimmed(row.get_ref(1).ok().map(sql_value_to_json));
                    let cwd = json_opt_trimmed(row.get_ref(2).ok().map(sql_value_to_json));
                    let row_model = json_opt_trimmed(row.get_ref(3).ok().map(sql_value_to_json));
                    let created_val = row.get_ref(4).ok().map(sql_value_to_json);
                    let updated_val = row.get_ref(5).ok().map(sql_value_to_json);
                    let payload_val = row.get_ref(6).ok().map(sql_value_to_json);

                    let mut records: Vec<Value> = Vec::new();

                    if let (Some(mt), Some(fk)) = (msg_table, fk_col) {
                        let m_sql = format!(
                            "SELECT
                                {},
                                {},
                                {},
                                {},
                                {},
                                {},
                                {}
                             FROM {mt} WHERE {fk} = ?1 ORDER BY {m_order}",
                            pick_col(&m_cols, &["role", "sender", "author", "type"], "role"),
                            pick_col(&m_cols, &["content", "text", "body", "message"], "content"),
                            pick_col(
                                &m_cols,
                                &["thinking", "reasoning", "reasoning_content"],
                                "thinking"
                            ),
                            pick_col(&m_cols, &["tool_calls", "toolCalls"], "tool_calls"),
                            pick_col(&m_cols, &["model", "model_id"], "model"),
                            pick_col(&m_cols, &["created_at", "timestamp", "create_time"], "created_at"),
                            pick_col(&m_cols, &["data", "payload", "metadata"], "data"),
                        );
                        if let Ok(mut m_stmt) = conn.prepare(&m_sql) {
                            if let Ok(mut m_rows) = m_stmt.query([&sid]) {
                                while let Ok(Some(m_row)) = m_rows.next() {
                                    let role = m_row.get_ref(0).ok().map(sql_value_to_json);
                                    let content_raw = m_row.get_ref(1).ok().map(sql_value_to_json);
                                    let thinking = m_row.get_ref(2).ok().map(sql_value_to_json);
                                    let tool_calls = m_row.get_ref(3).ok().map(sql_value_to_json);
                                    let msg_model = json_opt_trimmed(
                                        m_row.get_ref(4).ok().map(sql_value_to_json),
                                    );
                                    let ts = m_row.get_ref(5).ok().map(sql_value_to_json);
                                    let data_raw = m_row.get_ref(6).ok().map(sql_value_to_json);

                                    let mut rec = Map::new();
                                    if let Some(d_val) = data_raw.filter(|v| !v.is_null()) {
                                        if let Value::Object(obj) = parse_json_value_if_string(d_val)
                                        {
                                            rec.extend(obj);
                                        }
                                    }
                                    if !rec.contains_key("role") {
                                        if let Some(r) = role.filter(|v| !v.is_null()) {
                                            rec.insert("role".into(), r);
                                        }
                                    }
                                    if !rec.contains_key("content") {
                                        if let Some(c) = content_raw.filter(|v| !v.is_null()) {
                                            rec.insert("content".into(), parse_json_value_if_string(c));
                                        }
                                    }
                                    if !rec.contains_key("thinking") {
                                        if let Some(th) = thinking.filter(|v| !v.is_null()) {
                                            rec.insert("thinking".into(), th);
                                        }
                                    }
                                    if !rec.contains_key("tool_calls") {
                                        if let Some(tc) = tool_calls.filter(|v| !v.is_null()) {
                                            rec.insert("tool_calls".into(), tc);
                                        }
                                    }
                                    if !rec.contains_key("model") {
                                        if let Some(m) = msg_model.or_else(|| row_model.clone()) {
                                            rec.insert("model".into(), Value::String(m));
                                        }
                                    }
                                    if !rec.contains_key("timestamp") {
                                        if let Some(t) = ts.filter(|v| !v.is_null()) {
                                            rec.insert("timestamp".into(), t);
                                        }
                                    }
                                    records.push(Value::Object(rec));
                                }
                            }
                        }
                    }

                    if records.is_empty() {
                        if let Some(payload) = payload_val.filter(|v| !v.is_null()) {
                            records.extend(extract_records_from_json_blob(payload));
                        }
                    }

                    let built = build_turns_from_generic_records(harness, &records, opts);
                    if built.turns.is_empty() {
                        continue;
                    }
                    let mut models_set: BTreeSet<String> = built.models_used.into_iter().collect();
                    if let Some(m) = row_model {
                        models_set.insert(m);
                    }
                    let first_ts = created_val
                        .as_ref()
                        .and_then(normalize_timestamp)
                        .or(built.first_timestamp)
                        .unwrap_or_else(|| mtime_iso.clone());
                    let last_ts = updated_val
                        .as_ref()
                        .and_then(normalize_timestamp)
                        .or(built.last_timestamp)
                        .unwrap_or_else(|| first_ts.clone());

                    results.push(ParsedSecondarySession {
                        title: derive_session_title(
                            &[title_col.as_deref(), built.first_user_text.as_deref()],
                            display_name,
                            &sid,
                        ),
                        session_id: sid,
                        cwd,
                        turns: built.turns,
                        models_used: models_set.into_iter().collect(),
                        first_timestamp: first_ts,
                        last_timestamp: last_ts,
                        source_path: db_path.to_path_buf(),
                        from_sqlite: true,
                    });
                }

                if !results.is_empty() {
                    return Ok(results);
                }
            }
        }

        // Fallback: flat message table grouped by session/thread/chat/conversation/bot ID
        if let Some(mt) = msg_table {
            let m_cols = list_sqlite_columns(conn, mt);
            let group_col = ["session_id", "thread_id", "chat_id", "conversation_id", "bot_id"]
                .iter()
                .copied()
                .find(|c| m_cols.contains(*c));
            let order_expr = if m_cols.contains("created_at") {
                "created_at ASC, rowid ASC"
            } else if m_cols.contains("timestamp") {
                "timestamp ASC, rowid ASC"
            } else {
                "rowid ASC"
            };
            let group_sel = group_col
                .map(|c| format!("{c} AS group_id"))
                .unwrap_or_else(|| "'default' AS group_id".to_string());

            let sql = format!(
                "SELECT
                    {group_sel},
                    {},
                    {},
                    {},
                    {},
                    {},
                    {}
                 FROM {mt} ORDER BY {order_expr}",
                pick_col(&m_cols, &["role", "sender", "author", "direction"], "role"),
                pick_col(&m_cols, &["content", "text", "body", "message"], "content"),
                pick_col(&m_cols, &["thinking", "reasoning"], "thinking"),
                pick_col(&m_cols, &["model", "model_id"], "model"),
                pick_col(&m_cols, &["cwd", "workspace_path"], "cwd"),
                pick_col(&m_cols, &["created_at", "timestamp"], "created_at"),
            );

            let mut stmt = conn.prepare(&sql)?;
            let mut rows = stmt.query([])?;

            #[allow(clippy::type_complexity)]
            let mut grouped: BTreeMap<
                String,
                Vec<(
                    Option<Value>,
                    Option<Value>,
                    Option<Value>,
                    Option<Value>,
                    Option<String>,
                    Option<Value>,
                )>,
            > = BTreeMap::new();

            while let Some(r) = rows.next()? {
                let gid = json_opt_trimmed(r.get_ref(0).ok().map(sql_value_to_json))
                    .unwrap_or_else(|| "default".to_string());
                let role = r.get_ref(1).ok().map(sql_value_to_json);
                let content = r.get_ref(2).ok().map(sql_value_to_json);
                let thinking = r.get_ref(3).ok().map(sql_value_to_json);
                let model = r.get_ref(4).ok().map(sql_value_to_json);
                let cwd = json_opt_trimmed(r.get_ref(5).ok().map(sql_value_to_json));
                let ts = r.get_ref(6).ok().map(sql_value_to_json);
                grouped
                    .entry(gid)
                    .or_default()
                    .push((role, content, thinking, model, cwd, ts));
            }

            for (gid, group_rows) in grouped {
                let mut cwd: Option<String> = None;
                let mut records: Vec<Value> = Vec::new();
                for (role, content, thinking, model, row_cwd, ts) in group_rows {
                    if cwd.is_none() {
                        cwd = row_cwd;
                    }
                    let mapped_role = match role.as_ref().and_then(Value::as_str) {
                        Some("inbound" | "incoming") => Some(Value::String("user".into())),
                        Some("outbound" | "outgoing") => Some(Value::String("assistant".into())),
                        _ => role,
                    };
                    let mut rec = Map::new();
                    if let Some(r) = mapped_role.filter(|v| !v.is_null()) {
                        rec.insert("role".into(), r);
                    }
                    if let Some(c) = content.filter(|v| !v.is_null()) {
                        rec.insert("content".into(), parse_json_value_if_string(c));
                    }
                    if let Some(th) = thinking.filter(|v| !v.is_null()) {
                        rec.insert("thinking".into(), th);
                    }
                    if let Some(m) = model.filter(|v| !v.is_null()) {
                        rec.insert("model".into(), m);
                    }
                    if let Some(t) = ts.filter(|v| !v.is_null()) {
                        rec.insert("timestamp".into(), t);
                    }
                    records.push(Value::Object(rec));
                }

                let built = build_turns_from_generic_records(harness, &records, opts);
                if built.turns.is_empty() {
                    continue;
                }
                results.push(ParsedSecondarySession {
                    title: derive_session_title(
                        &[built.first_user_text.as_deref()],
                        display_name,
                        &gid,
                    ),
                    session_id: gid,
                    cwd,
                    turns: built.turns,
                    models_used: built.models_used,
                    first_timestamp: built
                        .first_timestamp
                        .unwrap_or_else(|| mtime_iso.clone()),
                    last_timestamp: built.last_timestamp.unwrap_or_else(|| mtime_iso.clone()),
                    source_path: db_path.to_path_buf(),
                    from_sqlite: true,
                });
            }
        }

        Ok(results)
    })
}

fn export_parsed_secondary(
    harness: HarnessId,
    m: ParsedSecondarySession,
    opts: &ExportOptions,
) -> ExportedSession {
    let turns = filter_turns_since_step(m.turns, opts.since_step_index);
    let context_md = synthesize_markdown_context(
        harness,
        &m.title,
        &m.session_id,
        m.cwd.as_deref(),
        &m.models_used,
        &turns,
    );
    let metadata = if m.models_used.is_empty() {
        None
    } else {
        Some(json!({ "modelsUsed": m.models_used }))
    };
    ExportedSession {
        harness,
        conversation_id: m.session_id,
        title: m.title,
        workspace_paths: m.cwd.iter().cloned().collect(),
        project_path: m.cwd,
        code_commit_sha: None,
        code_branch: None,
        tags: vec![harness.as_str().to_string()],
        created_at: m.first_timestamp,
        updated_at: m.last_timestamp,
        turns,
        artifacts: Vec::new(),
        context_markdown: Some(context_md),
        metadata,
    }
}

fn summaries_from_parsed(
    harness: HarnessId,
    env: &AdapterEnv,
    filter: &ListFilter,
    sessions: Vec<ParsedSecondarySession>,
) -> Vec<LiveSessionSummary> {
    let mut summaries = Vec::new();
    for s in sessions {
        if s.turns.is_empty() {
            continue;
        }
        if let Some(ref target_proj) = filter.project_path {
            let Some(ref cand) = s.cwd else {
                continue;
            };
            if !paths_match_project(env, cand, target_proj) {
                continue;
            }
        }
        let updated_mtime_ms =
            parse_timestamp_ms(&s.last_timestamp).or_else(|| safe_stat_mtime_ms(&s.source_path));
        if let (Some(cutoff), Some(actual)) = (filter.modified_after_ms, updated_mtime_ms) {
            if actual < cutoff {
                continue;
            }
        }
        summaries.push(LiveSessionSummary {
            harness,
            conversation_id: s.session_id,
            title: s.title,
            workspace_paths: s.cwd.iter().cloned().collect(),
            project_path: s.cwd,
            updated_at: s.last_timestamp,
            updated_mtime_ms,
            step_count: Some(s.turns.len() as u64),
            status: None,
            harness_project_id: None,
            parent_conversation_id: None,
            has_transcript: true,
            has_native_store: s.from_sqlite,
        });
    }
    summaries.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    if let Some(limit) = filter.limit.filter(|&l| l > 0) {
        summaries.truncate(limit);
    }
    summaries
}

// ===========================================================================
// Shared Secondary SQLite Adapter (Dim, Alma, OpenMausBot, CatPaw)
// ===========================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecondarySqliteKind {
    Dim,
    Alma,
    Openmausbot,
    Catpaw,
}

#[derive(Debug, Clone)]
pub struct SecondarySqliteAdapter {
    pub kind: SecondarySqliteKind,
    pub dir_override: Option<PathBuf>,
    pub default_env: Option<AdapterEnv>,
}

impl SecondarySqliteAdapter {
    pub fn dim() -> Self {
        Self {
            kind: SecondarySqliteKind::Dim,
            dir_override: None,
            default_env: None,
        }
    }

    pub fn alma() -> Self {
        Self {
            kind: SecondarySqliteKind::Alma,
            dir_override: None,
            default_env: None,
        }
    }

    pub fn openmausbot() -> Self {
        Self {
            kind: SecondarySqliteKind::Openmausbot,
            dir_override: None,
            default_env: None,
        }
    }

    pub fn catpaw() -> Self {
        Self {
            kind: SecondarySqliteKind::Catpaw,
            dir_override: None,
            default_env: None,
        }
    }

    pub fn with_env(mut self, env: AdapterEnv) -> Self {
        self.default_env = Some(env);
        self
    }

    pub fn with_dir(mut self, dir: PathBuf) -> Self {
        self.dir_override = Some(dir);
        self
    }

    fn effective_env(&self, override_env: Option<&AdapterEnv>) -> AdapterEnv {
        override_env
            .cloned()
            .or_else(|| self.default_env.clone())
            .unwrap_or_else(AdapterEnv::current)
    }

    fn cli_command(&self) -> Option<&'static str> {
        match self.kind {
            SecondarySqliteKind::Dim => Some("dima"),
            SecondarySqliteKind::Alma
            | SecondarySqliteKind::Openmausbot
            | SecondarySqliteKind::Catpaw => None,
        }
    }

    fn session_tables(&self) -> &'static [&'static str] {
        match self.kind {
            SecondarySqliteKind::Dim => &["agent_sessions", "sessions"],
            SecondarySqliteKind::Alma => &["threads", "chat_threads", "conversations", "sessions"],
            SecondarySqliteKind::Openmausbot => &["sessions", "threads", "conversations", "chats"],
            SecondarySqliteKind::Catpaw => &["t_conversations", "conversations", "sessions"],
        }
    }

    fn message_tables(&self) -> &'static [&'static str] {
        match self.kind {
            SecondarySqliteKind::Dim => &["agent_messages", "session_messages", "messages"],
            SecondarySqliteKind::Alma => &["messages", "chat_messages", "thread_messages"],
            SecondarySqliteKind::Openmausbot => &["messages", "chat_messages"],
            SecondarySqliteKind::Catpaw => {
                &["t_messages", "messages", "t_conversation_messages"]
            }
        }
    }

    /// Returns `(root_dirs, db_paths)`.
    fn resolve_paths(&self, env: &AdapterEnv) -> (Vec<PathBuf>, Vec<PathBuf>) {
        match self.kind {
            SecondarySqliteKind::Dim => {
                let dim_home = if let Some(ref custom) = self.dir_override {
                    custom.clone()
                } else if let Some(env_dir) = env.env_var("DIMCODE_HOME") {
                    resolve_path_lexical(env, env_dir)
                } else {
                    env.home_dir.join(".dimcode-alpha")
                };
                let db = dim_home.join("rust").join("dimcode.sqlite");
                (vec![dim_home], vec![db])
            }
            SecondarySqliteKind::Alma => {
                let dirs = if let Some(ref custom) = self.dir_override {
                    vec![custom.clone()]
                } else if let Some(env_dir) = env.env_var("ALMA_DATA_DIR") {
                    vec![resolve_path_lexical(env, env_dir)]
                } else {
                    resolve_app_data_dirs(env, &["alma"])
                };
                let dbs = dirs.iter().map(|d| d.join("chat_threads.db")).collect();
                (dirs, dbs)
            }
            SecondarySqliteKind::Openmausbot => {
                let mut roots = Vec::new();
                let mut push_unique = |p: PathBuf| {
                    if !roots.contains(&p) {
                        roots.push(p);
                    }
                };
                if let Some(ref custom) = self.dir_override {
                    push_unique(custom.clone());
                } else {
                    if let Some(env_dir) = env.env_var("OMB_DATA_DIR") {
                        push_unique(resolve_path_lexical(env, env_dir));
                    }
                    push_unique(env.home_dir.join(".openmausbot"));
                    if env.is_windows {
                        if let Some(local) = env.env_var("LOCALAPPDATA") {
                            push_unique(resolve_path_lexical(env, local).join("openmausbot"));
                        }
                    }
                }
                let dbs = roots.iter().map(|r| r.join("messages.db")).collect();
                (roots, dbs)
            }
            SecondarySqliteKind::Catpaw => {
                let db = if let Some(ref custom) = self.dir_override {
                    if custom.extension().is_some() {
                        custom.clone()
                    } else {
                        custom.join("globalCache.sqlite")
                    }
                } else if let Some(env_dir) = env.env_var("CATPAW_DATA_DIR") {
                    let base = resolve_path_lexical(env, env_dir);
                    if base.extension().is_some() {
                        base
                    } else {
                        base.join("globalCache.sqlite")
                    }
                } else {
                    env.home_dir
                        .join(".sankuai")
                        .join("CatPawAI")
                        .join("sqliteDB")
                        .join("globalCache.sqlite")
                };
                let root = db
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| db.clone());
                (vec![root], vec![db])
            }
        }
    }

    fn load_all(
        &self,
        env: &AdapterEnv,
        opts: &ExportOptions,
    ) -> (Vec<ParsedSecondarySession>, Option<PathBuf>) {
        let (_, db_paths) = self.resolve_paths(env);
        let mut by_id: HashMap<String, ParsedSecondarySession> = HashMap::new();
        let mut tcc_blocked: Option<PathBuf> = None;

        for db_path in db_paths {
            if env.is_tcc_protected(&db_path) {
                tcc_blocked.get_or_insert(db_path);
                continue;
            }
            if !db_path.is_file() {
                continue;
            }
            let sessions = read_flexible_sqlite_sessions(
                self.id(),
                self.display_name(),
                &db_path,
                self.session_tables(),
                self.message_tables(),
                opts,
            );
            for s in sessions {
                let replace = match by_id.get(&s.session_id) {
                    None => true,
                    Some(prev) => s.last_timestamp > prev.last_timestamp,
                };
                if replace {
                    by_id.insert(s.session_id.clone(), s);
                }
            }
        }

        (by_id.into_values().collect(), tcc_blocked)
    }
}

#[async_trait::async_trait]
impl HarnessAdapter for SecondarySqliteAdapter {
    fn id(&self) -> HarnessId {
        match self.kind {
            SecondarySqliteKind::Dim => HarnessId::Dim,
            SecondarySqliteKind::Alma => HarnessId::Alma,
            SecondarySqliteKind::Openmausbot => HarnessId::Openmausbot,
            SecondarySqliteKind::Catpaw => HarnessId::Catpaw,
        }
    }

    fn display_name(&self) -> &'static str {
        match self.kind {
            SecondarySqliteKind::Dim => "Dim",
            SecondarySqliteKind::Alma => "Alma",
            SecondarySqliteKind::Openmausbot => "OpenMausBot",
            SecondarySqliteKind::Catpaw => "CatPaw",
        }
    }

    async fn detect(&self, env: &AdapterEnv) -> AdapterResult<HarnessDetection> {
        let (roots, db_paths) = self.resolve_paths(env);
        for db_path in &db_paths {
            if !env.is_tcc_protected(db_path) && db_path.exists() {
                return Ok(HarnessDetection {
                    harness: self.id(),
                    display_name: self.display_name().to_string(),
                    detected: true,
                    data_dir: Some(db_path.clone()),
                    details: None,
                });
            }
        }

        match self.kind {
            SecondarySqliteKind::Catpaw => {
                // CatPaw MUST ONLY detect when globalCache.sqlite exists (not empty ~/.sankuai)
            }
            SecondarySqliteKind::Dim => {
                for root in &roots {
                    if !env.is_tcc_protected(root) && root.exists() {
                        return Ok(HarnessDetection {
                            harness: self.id(),
                            display_name: self.display_name().to_string(),
                            detected: true,
                            data_dir: Some(root.clone()),
                            details: None,
                        });
                    }
                }
                if let Some(bin) = find_binary("dima", env) {
                    return Ok(HarnessDetection {
                        harness: self.id(),
                        display_name: self.display_name().to_string(),
                        detected: true,
                        data_dir: Some(bin),
                        details: None,
                    });
                }
            }
            SecondarySqliteKind::Alma => {
                for root in &roots {
                    if !env.is_tcc_protected(root) && root.exists() {
                        return Ok(HarnessDetection {
                            harness: self.id(),
                            display_name: self.display_name().to_string(),
                            detected: true,
                            data_dir: Some(root.clone()),
                            details: None,
                        });
                    }
                }
                if let Some(app) = find_mac_app(&["Alma.app"], env) {
                    return Ok(HarnessDetection {
                        harness: self.id(),
                        display_name: self.display_name().to_string(),
                        detected: true,
                        data_dir: Some(app),
                        details: None,
                    });
                }
            }
            SecondarySqliteKind::Openmausbot => {
                for root in &roots {
                    if !env.is_tcc_protected(root) && root.exists() {
                        return Ok(HarnessDetection {
                            harness: self.id(),
                            display_name: self.display_name().to_string(),
                            detected: true,
                            data_dir: Some(root.clone()),
                            details: None,
                        });
                    }
                }
                if let Some(app) = find_mac_app(&["OpenMausBot.app"], env) {
                    return Ok(HarnessDetection {
                        harness: self.id(),
                        display_name: self.display_name().to_string(),
                        detected: true,
                        data_dir: Some(app),
                        details: None,
                    });
                }
            }
        }

        Ok(HarnessDetection {
            harness: self.id(),
            display_name: self.display_name().to_string(),
            detected: false,
            data_dir: None,
            details: None,
        })
    }

    async fn list_sessions(&self, filter: &ListFilter) -> AdapterResult<Vec<LiveSessionSummary>> {
        let env = self.effective_env(filter.env.as_ref());
        let default_opts = ExportOptions {
            env: Some(env.clone()),
            include_tool_results: false,
            include_system_messages: false,
            include_native_mirror: false,
            include_full_transcript: false,
            since_step_index: None,
        };
        let (sessions, _) = self.load_all(&env, &default_opts);
        Ok(summaries_from_parsed(self.id(), &env, filter, sessions))
    }

    async fn export_session(
        &self,
        conversation_id: &str,
        opts: &ExportOptions,
    ) -> AdapterResult<ExportedSession> {
        let env = self.effective_env(opts.env.as_ref());
        let (sessions, tcc_blocked) = self.load_all(&env, opts);
        let matched = sessions
            .into_iter()
            .find(|s| s.session_id == conversation_id);
        let Some(m) = matched else {
            if let Some(blocked) = tcc_blocked {
                return Err(AdapterError::TccProtectedPath {
                    path: blocked.display().to_string(),
                });
            }
            return Err(AdapterError::ConversationNotFound {
                harness: self.id(),
                conversation_id: conversation_id.to_string(),
            });
        };
        Ok(export_parsed_secondary(self.id(), m, opts))
    }

    async fn restore_head(
        &self,
        snapshot: &HydratedHeadSnapshot,
        opts: &RestoreOptions,
    ) -> AdapterResult<RestoreResult> {
        let env = self.effective_env(opts.env.as_ref());
        let mut effective_opts = opts.clone();
        effective_opts.env = Some(env);
        create_handoff_restore(
            self.id(),
            self.display_name(),
            snapshot,
            &effective_opts,
            None::<fn(&Path, &Path) -> String>,
            self.cli_command(),
        )
    }
}

// ===========================================================================
// LiveAgent JSONL Adapter (`$LIVEAGENT_HOME` / `$K_BRAIN_HOME` / `~/.liveagent`)
// ===========================================================================

#[derive(Debug, Clone, Default)]
pub struct LiveAgentAdapter {
    pub root_dir_override: Option<PathBuf>,
    pub default_env: Option<AdapterEnv>,
}

impl LiveAgentAdapter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_env(env: AdapterEnv) -> Self {
        Self {
            root_dir_override: None,
            default_env: Some(env),
        }
    }

    pub fn with_dir(root_dir: PathBuf) -> Self {
        Self {
            root_dir_override: Some(root_dir),
            default_env: None,
        }
    }

    fn effective_env(&self, override_env: Option<&AdapterEnv>) -> AdapterEnv {
        override_env
            .cloned()
            .or_else(|| self.default_env.clone())
            .unwrap_or_else(AdapterEnv::current)
    }

    fn resolve_roots(&self, env: &AdapterEnv) -> Vec<PathBuf> {
        if let Some(ref custom) = self.root_dir_override {
            return vec![custom.clone()];
        }
        let mut roots = Vec::new();
        let mut push_unique = |p: PathBuf| {
            if !roots.contains(&p) {
                roots.push(p);
            }
        };
        if let Some(v) = env.env_var("LIVEAGENT_HOME") {
            push_unique(resolve_path_lexical(env, v));
        }
        if let Some(v) = env.env_var("K_BRAIN_HOME") {
            push_unique(resolve_path_lexical(env, v));
        }
        push_unique(env.home_dir.join(".liveagent"));
        if env.is_windows {
            if let Some(local) = env.env_var("LOCALAPPDATA") {
                push_unique(resolve_path_lexical(env, local).join("LiveAgent"));
            }
        }
        roots
    }

    fn find_session_files(&self, env: &AdapterEnv) -> (Vec<PathBuf>, Option<PathBuf>) {
        let mut files = Vec::new();
        let mut tcc_blocked: Option<PathBuf> = None;
        for root in self.resolve_roots(env) {
            let sess_dir = root.join("sessions");
            if env.is_tcc_protected(&root) || env.is_tcc_protected(&sess_dir) {
                tcc_blocked.get_or_insert(sess_dir);
                continue;
            }
            if sess_dir.is_dir() {
                files.extend(walk_files(&sess_dir, 6, |_, name| {
                    name == "session.jsonl" || name.ends_with(".jsonl")
                }));
            }
        }
        files.sort();
        files.dedup();
        (files, tcc_blocked)
    }
}

fn parse_liveagent_file(file_path: &Path, opts: &ExportOptions) -> Option<ParsedSecondarySession> {
    let raw = fs::read_to_string(file_path).ok()?;
    let mut session_id = file_path
        .parent()
        .and_then(|p| p.file_name())
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "session".to_string());
    let mut cwd: Option<String> = None;
    let mut explicit_title: Option<String> = None;
    let mut meta_created: Option<String> = None;
    let mut records: Vec<Value> = Vec::new();

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let Some(obj) = val.as_object() else {
            continue;
        };
        let t = obj.get("type").and_then(Value::as_str).unwrap_or("");
        if matches!(t, "session" | "meta" | "session_start") {
            if let Some(id) = obj
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                session_id = id.to_string();
            }
            if cwd.is_none() {
                if let Some(c) = obj
                    .get("cwd")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    cwd = Some(c.to_string());
                }
            }
            if explicit_title.is_none() {
                if let Some(ti) = obj
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    explicit_title = Some(ti.to_string());
                }
            }
            if meta_created.is_none() {
                meta_created = obj
                    .get("timestamp")
                    .or_else(|| obj.get("createdAt"))
                    .or_else(|| obj.get("created_at"))
                    .and_then(normalize_timestamp);
            }
            continue;
        }
        if cwd.is_none() {
            if let Some(c) = obj
                .get("cwd")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                cwd = Some(c.to_string());
            }
        }
        if explicit_title.is_none() {
            if let Some(ti) = obj
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                explicit_title = Some(ti.to_string());
            }
        }
        records.push(val);
    }

    let built = build_turns_from_generic_records(HarnessId::Liveagent, &records, opts);
    let mtime_iso = safe_stat_mtime_iso(file_path);

    Some(ParsedSecondarySession {
        title: derive_session_title(
            &[explicit_title.as_deref(), built.first_user_text.as_deref()],
            "LiveAgent",
            &session_id,
        ),
        session_id,
        cwd,
        turns: built.turns,
        models_used: built.models_used,
        first_timestamp: meta_created
            .or(built.first_timestamp)
            .unwrap_or_else(|| mtime_iso.clone()),
        last_timestamp: built.last_timestamp.unwrap_or(mtime_iso),
        source_path: file_path.to_path_buf(),
        from_sqlite: false,
    })
}

#[async_trait::async_trait]
impl HarnessAdapter for LiveAgentAdapter {
    fn id(&self) -> HarnessId {
        HarnessId::Liveagent
    }

    fn display_name(&self) -> &'static str {
        "LiveAgent"
    }

    async fn detect(&self, env: &AdapterEnv) -> AdapterResult<HarnessDetection> {
        for root in self.resolve_roots(env) {
            let sess = root.join("sessions");
            if !env.is_tcc_protected(&sess) && sess.exists() {
                return Ok(HarnessDetection {
                    harness: self.id(),
                    display_name: self.display_name().to_string(),
                    detected: true,
                    data_dir: Some(sess),
                    details: None,
                });
            }
            if !env.is_tcc_protected(&root) && root.exists() {
                return Ok(HarnessDetection {
                    harness: self.id(),
                    display_name: self.display_name().to_string(),
                    detected: true,
                    data_dir: Some(root),
                    details: None,
                });
            }
        }
        if let Some(mac_app) = find_mac_app(&["LiveAgent.app"], env) {
            return Ok(HarnessDetection {
                harness: self.id(),
                display_name: self.display_name().to_string(),
                detected: true,
                data_dir: Some(mac_app),
                details: None,
            });
        }
        Ok(HarnessDetection {
            harness: self.id(),
            display_name: self.display_name().to_string(),
            detected: false,
            data_dir: None,
            details: None,
        })
    }

    async fn list_sessions(&self, filter: &ListFilter) -> AdapterResult<Vec<LiveSessionSummary>> {
        let env = self.effective_env(filter.env.as_ref());
        let default_opts = ExportOptions {
            env: Some(env.clone()),
            include_tool_results: false,
            include_system_messages: false,
            include_native_mirror: false,
            include_full_transcript: false,
            since_step_index: None,
        };
        let (files, _) = self.find_session_files(&env);
        let mut sessions = Vec::new();
        for file_path in files {
            if should_skip_by_mtime(&file_path, filter.modified_after_ms) {
                continue;
            }
            if let Some(parsed) = parse_liveagent_file(&file_path, &default_opts) {
                if !parsed.turns.is_empty() {
                    sessions.push(parsed);
                }
            }
        }
        Ok(summaries_from_parsed(self.id(), &env, filter, sessions))
    }

    async fn export_session(
        &self,
        conversation_id: &str,
        opts: &ExportOptions,
    ) -> AdapterResult<ExportedSession> {
        let env = self.effective_env(opts.env.as_ref());
        let (files, tcc_blocked) = self.find_session_files(&env);
        let mut matched: Option<ParsedSecondarySession> = None;
        for file_path in files {
            if let Some(parsed) = parse_liveagent_file(&file_path, opts) {
                if parsed.session_id == conversation_id {
                    matched = Some(parsed);
                    break;
                }
            }
        }
        let Some(m) = matched else {
            if let Some(blocked) = tcc_blocked {
                return Err(AdapterError::TccProtectedPath {
                    path: blocked.display().to_string(),
                });
            }
            return Err(AdapterError::ConversationNotFound {
                harness: self.id(),
                conversation_id: conversation_id.to_string(),
            });
        };
        Ok(export_parsed_secondary(self.id(), m, opts))
    }

    async fn restore_head(
        &self,
        snapshot: &HydratedHeadSnapshot,
        opts: &RestoreOptions,
    ) -> AdapterResult<RestoreResult> {
        let env = self.effective_env(opts.env.as_ref());
        let mut effective_opts = opts.clone();
        effective_opts.env = Some(env);
        create_handoff_restore(
            self.id(),
            self.display_name(),
            snapshot,
            &effective_opts,
            None::<fn(&Path, &Path) -> String>,
            None,
        )
    }
}
