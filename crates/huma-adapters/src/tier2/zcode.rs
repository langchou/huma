//! Tier 2 Adapter #1: `zcode` (ZCode CLI & ZCode v2 Desktop).
//!
//! Features:
//! - Honors `ZCODE_HOME` env override; defaults to `~/.zcode`
//! - Strictly read-only WAL-safe SQLite reader for `cli/db/db.sqlite` (`session` + `message` + `part`)
//!   joined with `v2/tasks-index.sqlite` (`tasks` metadata), plus flat `.jsonl`/`.json` session fallback
//! - Filters `parent_id` child sessions and `task_type == "selection_side_chat"` unless `include_subagents`
//! - Native bidirectional SQLite restore (`cli/db/db.sqlite` + optional `v2/tasks-index.sqlite`) with
//!   pre-write backup, collision guard, multi-head `target_conversation_id` coexistence, and `RestoreMode::Handoff`
//! - Pure-lexical macOS TCC zero-syscall protection before any filesystem or SQLite syscall

use crate::error::{AdapterError, AdapterResult};
use crate::generic::handoff::{create_handoff_restore, materialize_handoff_bundle};
use crate::generic::sqlite_driver::{
    list_sqlite_columns, list_sqlite_tables, sql_value_to_json, with_readonly_sqlite_or_default,
};
use crate::generic::utils::{
    backup_existing_file, canonicalize_path, filter_turns_since_step, is_safe_id, is_valid_uuid,
    normalize_timestamp, now_iso, parse_timestamp_ms, paths_match_project, resolve_path_lexical,
    safe_stat_mtime_iso, safe_stat_mtime_ms, sanitize_safe_id, shell_quote_double,
    synthesize_markdown_context, truncate_with_char_count_suffix, truncate_with_ellipsis,
};
use crate::types::{
    AdapterEnv, ExportOptions, ExportedSession, ExportedTurn, HarnessAdapter, HarnessDetection,
    HydratedHeadSnapshot, ListFilter, LiveSessionSummary, RestoreMode, RestoreOptions,
    RestoreResult,
};
use huma_core::ids::HarnessId;
use huma_core::model::{TokenUsage, ToolCall, TurnRole, TurnStatus, TurnType};
use rusqlite::{params, types::ToSql, Connection};
use serde_json::{json, Map, Value};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;
use uuid::Uuid;

#[derive(Debug, Clone, Default)]
pub struct ZcodeAdapter {
    pub zcode_dir_override: Option<PathBuf>,
    pub default_env: Option<AdapterEnv>,
}

impl ZcodeAdapter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_dir(zcode_dir: PathBuf) -> Self {
        Self {
            zcode_dir_override: Some(zcode_dir),
            default_env: None,
        }
    }

    pub fn with_env(env: AdapterEnv) -> Self {
        Self {
            zcode_dir_override: None,
            default_env: Some(env),
        }
    }

    fn effective_env(&self, override_env: Option<&AdapterEnv>) -> AdapterEnv {
        override_env
            .cloned()
            .or_else(|| self.default_env.clone())
            .unwrap_or_else(AdapterEnv::current)
    }

    /// Returns `(zcode_dir, cli_db_path, v2_dir, v2_tasks_db_path)`.
    pub fn resolve_dirs(&self, env: &AdapterEnv) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
        let zcode_dir = if let Some(ref custom) = self.zcode_dir_override {
            custom.clone()
        } else if let Some(env_home) = env.env_var("ZCODE_HOME") {
            resolve_path_lexical(env, env_home)
        } else {
            env.home_dir.join(".zcode")
        };
        let cli_db_path = zcode_dir.join("cli").join("db").join("db.sqlite");
        let v2_dir = zcode_dir.join("v2");
        let v2_tasks_db_path = v2_dir.join("tasks-index.sqlite");
        (zcode_dir, cli_db_path, v2_dir, v2_tasks_db_path)
    }

    fn collect_flat_session_files(&self, env: &AdapterEnv, zcode_dir: &Path) -> Vec<PathBuf> {
        let dirs = [
            zcode_dir.join("sessions"),
            zcode_dir.join("cli").join("sessions"),
        ];
        let mut files = Vec::new();
        for dir in dirs {
            if env.is_tcc_protected(&dir) || !dir.is_dir() {
                continue;
            }
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let Ok(ft) = entry.file_type() else {
                    continue;
                };
                if !ft.is_file() {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.ends_with(".jsonl") || name.ends_with(".json") {
                    files.push(entry.path());
                }
            }
        }
        files.sort();
        files
    }

    fn load_all_parsed_sessions(
        &self,
        env: &AdapterEnv,
        opts: &ExportOptions,
    ) -> Vec<ParsedZcodeSession> {
        let (zcode_dir, cli_db_path, _, v2_tasks_db_path) = self.resolve_dirs(env);
        if env.is_tcc_protected(&zcode_dir) {
            return Vec::new();
        }

        let v2_tasks_map = if !env.is_tcc_protected(&v2_tasks_db_path) {
            read_v2_tasks_index_map(&v2_tasks_db_path)
        } else {
            HashMap::new()
        };

        let mut seen_ids: HashSet<String> = HashSet::new();
        let mut all_sessions: Vec<ParsedZcodeSession> = Vec::new();

        if !env.is_tcc_protected(&cli_db_path) && cli_db_path.is_file() {
            let sqlite_sessions =
                with_readonly_sqlite_or_default(&cli_db_path, Vec::new(), |conn| {
                    let tables = list_sqlite_tables(conn);
                    if !tables.contains("session") {
                        return Ok(Vec::new());
                    }
                    let cols = list_sqlite_columns(conn, "session");
                    let pick = |col: &str, fallback: &str| -> String {
                        if cols.contains(col) {
                            col.to_string()
                        } else {
                            format!("{fallback} AS {col}")
                        }
                    };
                    let order_col = if cols.contains("time_updated") {
                        "time_updated DESC"
                    } else {
                        "rowid DESC"
                    };
                    let sql = format!(
                        "SELECT
                            id,
                            {},
                            {},
                            {},
                            {},
                            {},
                            {},
                            {},
                            {},
                            {},
                            {},
                            {},
                            {}
                         FROM session
                         ORDER BY {order_col}",
                        pick("project_id", "'proj_default'"),
                        pick("workspace_id", "NULL"),
                        pick("parent_id", "NULL"),
                        pick("slug", "id"),
                        pick("directory", "''"),
                        pick("path", "NULL"),
                        pick("title", "''"),
                        pick("version", "'0.16.9'"),
                        pick("time_created", "0"),
                        pick("time_updated", "0"),
                        pick("time_archived", "NULL"),
                        pick("task_type", "'interactive'"),
                    );
                    let mut stmt = conn.prepare(&sql)?;
                    let mut rows = stmt.query([])?;
                    let mut parsed_rows = Vec::new();
                    while let Some(row) = rows.next()? {
                        let raw = RawZcodeSessionRow {
                            id: json_as_string(row.get_ref(0).ok()),
                            project_id: json_as_string(row.get_ref(1).ok()),
                            parent_id: json_as_opt_string(row.get_ref(3).ok()),
                            directory: json_as_string(row.get_ref(5).ok()),
                            path: json_as_opt_string(row.get_ref(6).ok()),
                            title: json_as_string(row.get_ref(7).ok()),
                            time_created: row.get_ref(9).ok().map(sql_value_to_json),
                            time_updated: row.get_ref(10).ok().map(sql_value_to_json),
                            time_archived: row.get_ref(11).ok().map(sql_value_to_json),
                            task_type: json_as_opt_string(row.get_ref(12).ok()),
                        };
                        if raw.id.trim().is_empty() {
                            continue;
                        }
                        let v2_task = v2_tasks_map.get(&raw.id);
                        let parsed = parse_sqlite_zcode_session(conn, &raw, v2_task, opts);
                        parsed_rows.push(parsed);
                    }
                    Ok(parsed_rows)
                });

            for s in sqlite_sessions {
                seen_ids.insert(s.session_id.clone());
                all_sessions.push(s);
            }
        }

        for file_path in self.collect_flat_session_files(env, &zcode_dir) {
            if let Some(parsed) = parse_flat_zcode_session_file(env, &file_path, opts) {
                if seen_ids.insert(parsed.session_id.clone()) {
                    all_sessions.push(parsed);
                }
            }
        }

        all_sessions
    }
}

/// Encodes an absolute project directory into ZCode's `proj_<normalized>` identifier
/// (e.g. `/Users/jonty/code/ruyi` -> `proj_users-jonty-code-ruyi`).
pub fn encode_zcode_project_id(env: &AdapterEnv, project_path: &Path) -> String {
    let resolved = resolve_path_lexical(env, project_path);
    let raw = resolved.to_string_lossy();
    let stripped = raw.trim_start_matches(['/', '\\']).to_ascii_lowercase();
    let mut normalized = String::with_capacity(stripped.len());
    let mut prev_sep = false;
    for ch in stripped.chars() {
        if matches!(ch, '/' | '\\' | ':') {
            if !prev_sep {
                normalized.push('-');
                prev_sep = true;
            }
        } else {
            normalized.push(ch);
            prev_sep = false;
        }
    }
    if normalized.is_empty() {
        "proj_default".to_string()
    } else {
        format!("proj_{normalized}")
    }
}

/// Normalizes a ZCode session identifier, preserving safe `sess_<safe>` IDs, converting raw UUIDs
/// into `sess_<uuid>`, and rejecting unsafe / shell-metacharacter payloads by issuing a fresh UUID.
pub fn normalize_zcode_session_id(raw_id: Option<&str>) -> String {
    let cleaned = raw_id.map(str::trim).unwrap_or("");
    if let Some(rest) = cleaned.strip_prefix("sess_") {
        if !rest.is_empty() && is_safe_id(rest) {
            return cleaned.to_string();
        }
    }
    if is_valid_uuid(cleaned) {
        return format!("sess_{}", cleaned.to_ascii_lowercase());
    }
    format!("sess_{}", Uuid::new_v4())
}

fn to_base36(mut n: u64) -> String {
    if n == 0 {
        return "0".to_string();
    }
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut buf = Vec::new();
    while n > 0 {
        buf.push(DIGITS[(n % 36) as usize] as char);
        n /= 36;
    }
    buf.into_iter().rev().collect()
}

fn generate_zcode_entity_id(prefix: &str, epoch_ms: i64) -> String {
    let ts_b36 = to_base36(epoch_ms.max(0) as u64);
    format!("{prefix}_{ts_b36}_{}", Uuid::new_v4())
}

fn iso_to_epoch_ms(iso: &str) -> i64 {
    parse_timestamp_ms(iso).unwrap_or_else(|| chrono::Utc::now().timestamp_millis())
}

fn value_to_iso(val: Option<&Value>) -> String {
    val.and_then(normalize_timestamp).unwrap_or_else(now_iso)
}

fn json_as_string(val: Option<rusqlite::types::ValueRef<'_>>) -> String {
    match val.map(sql_value_to_json) {
        Some(Value::String(s)) => s,
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn json_as_opt_string(val: Option<rusqlite::types::ValueRef<'_>>) -> Option<String> {
    match val.map(sql_value_to_json) {
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    }
}

#[derive(Debug, Clone)]
struct RawZcodeSessionRow {
    id: String,
    project_id: String,
    parent_id: Option<String>,
    directory: String,
    path: Option<String>,
    title: String,
    time_created: Option<Value>,
    time_updated: Option<Value>,
    time_archived: Option<Value>,
    task_type: Option<String>,
}

#[derive(Debug, Clone)]
struct RawZcodeTaskIndexRow {
    workspace_path: String,
    title: String,
    model: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ParsedZcodeSession {
    pub session_id: String,
    pub project_id: String,
    pub cwd: Option<String>,
    pub title: String,
    pub turns: Vec<ExportedTurn>,
    pub models_used: Vec<String>,
    pub first_timestamp: String,
    pub last_timestamp: String,
    pub parent_id: Option<String>,
    pub task_type: String,
    pub archived: bool,
    pub from_sqlite: bool,
}

fn derive_zcode_title(
    explicit_title: Option<&str>,
    first_user_text: Option<&str>,
    session_id: &str,
) -> String {
    if let Some(t) = explicit_title.map(str::trim).filter(|s| !s.is_empty()) {
        return t.to_string();
    }
    if let Some(u) = first_user_text {
        let first_line = u
            .split('\n')
            .next()
            .unwrap_or("")
            .trim_end_matches('\r')
            .trim();
        if !first_line.is_empty() {
            return truncate_with_ellipsis(first_line, 72);
        }
    }
    let short: String = session_id.chars().take(13).collect();
    format!("ZCode Session {short}")
}

fn read_v2_tasks_index_map(v2_tasks_db_path: &Path) -> HashMap<String, RawZcodeTaskIndexRow> {
    if !v2_tasks_db_path.is_file() {
        return HashMap::new();
    }
    with_readonly_sqlite_or_default(v2_tasks_db_path, HashMap::new(), |conn| {
        let tables = list_sqlite_tables(conn);
        if !tables.contains("tasks") {
            return Ok(HashMap::new());
        }
        let cols = list_sqlite_columns(conn, "tasks");
        if !cols.contains("task_id") {
            return Ok(HashMap::new());
        }
        let where_clause = if cols.contains("deleted") {
            " WHERE deleted = 0"
        } else {
            ""
        };
        let ws_col = if cols.contains("workspace_path") {
            "workspace_path"
        } else {
            "'' AS workspace_path"
        };
        let title_col = if cols.contains("title") {
            "title"
        } else {
            "'' AS title"
        };
        let model_col = if cols.contains("model") {
            "model"
        } else {
            "NULL AS model"
        };
        let sql = format!("SELECT task_id, {ws_col}, {title_col}, {model_col} FROM tasks{where_clause}");
        let mut stmt = conn.prepare(&sql)?;
        let mut rows = stmt.query([])?;
        let mut map = HashMap::new();
        while let Some(row) = rows.next()? {
            let task_id = json_as_string(row.get_ref(0).ok());
            if task_id.trim().is_empty() {
                continue;
            }
            map.insert(
                task_id,
                RawZcodeTaskIndexRow {
                    workspace_path: json_as_string(row.get_ref(1).ok()),
                    title: json_as_string(row.get_ref(2).ok()),
                    model: json_as_opt_string(row.get_ref(3).ok()),
                },
            );
        }
        Ok(map)
    })
}

fn map_zcode_tokens(raw: Option<&Value>) -> Option<TokenUsage> {
    let obj = raw?.as_object()?;
    let to_u64 = |v: &Value| -> Option<u64> {
        v.as_u64().or_else(|| {
            v.as_f64()
                .filter(|f| f.is_finite() && *f >= 0.0)
                .map(|f| f.floor() as u64)
        })
    };
    let input_tokens = obj.get("input").and_then(to_u64);
    let output_tokens = obj.get("output").and_then(to_u64);
    let cache_read_tokens = obj
        .get("cache")
        .and_then(Value::as_object)
        .and_then(|c| c.get("read"))
        .and_then(to_u64);
    let total_tokens = obj.get("total").and_then(to_u64).or_else(|| {
        if input_tokens.is_some() || output_tokens.is_some() {
            Some(input_tokens.unwrap_or(0) + output_tokens.unwrap_or(0))
        } else {
            None
        }
    });
    if input_tokens.is_none()
        && output_tokens.is_none()
        && cache_read_tokens.is_none()
        && total_tokens.is_none()
    {
        return None;
    }
    Some(TokenUsage {
        input_tokens,
        output_tokens,
        cache_read_tokens,
        total_tokens,
    })
}

fn map_zcode_error_status(err: Option<&Value>) -> TurnStatus {
    let Some(obj) = err.and_then(Value::as_object) else {
        return TurnStatus::Completed;
    };
    let data = obj.get("data").and_then(Value::as_object);
    let reason = data
        .and_then(|d| d.get("attribution"))
        .and_then(Value::as_object)
        .and_then(|a| a.get("reason"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let code = data
        .and_then(|d| d.get("code"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if reason == "cancelled" || code.contains("cancelled") {
        TurnStatus::Cancelled
    } else {
        TurnStatus::Error
    }
}

fn parse_sqlite_zcode_session(
    conn: &Connection,
    row: &RawZcodeSessionRow,
    v2_task: Option<&RawZcodeTaskIndexRow>,
    opts: &ExportOptions,
) -> ParsedZcodeSession {
    let tables = list_sqlite_tables(conn);
    let mut message_rows: Vec<(String, Option<Value>, String)> = Vec::new();
    if tables.contains("message") {
        let m_cols = list_sqlite_columns(conn, "message");
        let order_expr = if m_cols.contains("sequence") && m_cols.contains("time_created") {
            "COALESCE(sequence, time_created) ASC, time_created ASC, id ASC"
        } else if m_cols.contains("time_created") {
            "time_created ASC, id ASC"
        } else {
            "rowid ASC"
        };
        let tc_col = if m_cols.contains("time_created") {
            "time_created"
        } else {
            "NULL AS time_created"
        };
        let sql = format!("SELECT id, {tc_col}, data FROM message WHERE session_id = ?1 ORDER BY {order_expr}");
        if let Ok(mut stmt) = conn.prepare(&sql) {
            if let Ok(mut rows) = stmt.query([&row.id]) {
                while let Ok(Some(r)) = rows.next() {
                    let id = json_as_string(r.get_ref(0).ok());
                    let tc = r.get_ref(1).ok().map(sql_value_to_json);
                    let data = json_as_string(r.get_ref(2).ok());
                    message_rows.push((id, tc, data));
                }
            }
        }
    }

    let mut parts_by_msg: HashMap<String, Vec<String>> = HashMap::new();
    if tables.contains("part") {
        let p_cols = list_sqlite_columns(conn, "part");
        let order_expr = if p_cols.contains("sequence") && p_cols.contains("time_created") {
            "COALESCE(sequence, time_created) ASC, time_created ASC, id ASC"
        } else if p_cols.contains("time_created") {
            "time_created ASC, id ASC"
        } else {
            "rowid ASC"
        };
        let sql = format!(
            "SELECT message_id, data FROM part WHERE session_id = ?1 ORDER BY {order_expr}"
        );
        if let Ok(mut stmt) = conn.prepare(&sql) {
            if let Ok(mut rows) = stmt.query([&row.id]) {
                while let Ok(Some(r)) = rows.next() {
                    let mid = json_as_string(r.get_ref(0).ok());
                    let data = json_as_string(r.get_ref(1).ok());
                    parts_by_msg.entry(mid).or_default().push(data);
                }
            }
        }
    }

    let mut turns: Vec<ExportedTurn> = Vec::new();
    let mut models_set: BTreeSet<String> = BTreeSet::new();
    if let Some(m) = v2_task
        .and_then(|t| t.model.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        models_set.insert(m.to_string());
    }

    let mut first_user_text: Option<String> = None;
    let mut inferred_cwd: Option<String> = (!row.directory.trim().is_empty())
        .then(|| row.directory.trim().to_string())
        .or_else(|| {
            row.path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
        })
        .or_else(|| {
            v2_task
                .map(|t| t.workspace_path.trim())
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
        });
    let mut seq: u64 = 0;

    for (msg_id, msg_time_created, raw_data) in message_rows {
        let Ok(Value::Object(msg_data)) = serde_json::from_str::<Value>(&raw_data) else {
            continue;
        };
        let role = match msg_data.get("role").and_then(Value::as_str) {
            Some("user") => TurnRole::User,
            Some("assistant") => TurnRole::Assistant,
            _ => continue,
        };

        if inferred_cwd.is_none() {
            inferred_cwd = msg_data
                .get("path")
                .and_then(Value::as_object)
                .and_then(|p| p.get("cwd").or_else(|| p.get("root")))
                .and_then(Value::as_str)
                .or_else(|| {
                    msg_data
                        .get("contextSnapshot")
                        .and_then(Value::as_object)
                        .and_then(|cs| cs.get("envInfo"))
                        .and_then(Value::as_object)
                        .and_then(|ei| ei.get("cwd"))
                        .and_then(Value::as_str)
                })
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
        }

        let mut text_parts: Vec<String> = Vec::new();
        let mut reasoning_parts: Vec<String> = Vec::new();
        let mut tool_calls: Vec<ToolCall> = Vec::new();
        let mut step_finish_tokens: Option<Value> = None;

        if let Some(msg_parts) = parts_by_msg.get(&msg_id) {
            for raw_part in msg_parts {
                let Ok(Value::Object(part)) = serde_json::from_str::<Value>(raw_part) else {
                    continue;
                };
                match part.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        if let Some(t) = part
                            .get("text")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            text_parts.push(t.to_string());
                        }
                    }
                    Some("reasoning") => {
                        if let Some(t) = part
                            .get("text")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            reasoning_parts.push(t.to_string());
                        }
                    }
                    Some("tool") => {
                        let Some(tool_name) = part
                            .get("tool")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        else {
                            continue;
                        };
                        let state = part.get("state").and_then(Value::as_object);
                        let raw_output = state.and_then(|s| s.get("output"));
                        let normalized_output = match raw_output {
                            Some(Value::String(s)) => {
                                Some(Value::String(truncate_with_char_count_suffix(s, 8000)))
                            }
                            Some(other) if !other.is_null() => Some(other.clone()),
                            _ => None,
                        };
                        let tool_error = state
                            .and_then(|s| s.get("error"))
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string)
                            .or_else(|| {
                                let is_err = state
                                    .and_then(|s| s.get("status"))
                                    .and_then(Value::as_str)
                                    == Some("error");
                                if is_err {
                                    raw_output.and_then(Value::as_str).map(ToString::to_string)
                                } else {
                                    None
                                }
                            });

                        if opts.include_tool_results {
                            if let Some(Value::String(ref out_s)) = normalized_output {
                                if !out_s.trim().is_empty() {
                                    text_parts.push(out_s.trim().to_string());
                                }
                            }
                        }

                        tool_calls.push(ToolCall {
                            id: part
                                .get("callID")
                                .and_then(Value::as_str)
                                .map(ToString::to_string),
                            name: tool_name.to_string(),
                            arguments: state.and_then(|s| s.get("input")).cloned(),
                            output: normalized_output,
                            error: tool_error,
                        });
                    }
                    Some("step-finish") => {
                        if let Some(toks) = part.get("tokens") {
                            step_finish_tokens = Some(toks.clone());
                        }
                    }
                    _ => {}
                }
            }
        }

        let mut content = text_parts.join("\n\n").trim().to_string();
        let thinking = if reasoning_parts.is_empty() {
            None
        } else {
            Some(reasoning_parts.join("\n\n"))
        };
        let status = map_zcode_error_status(msg_data.get("error"));

        if content.is_empty() && thinking.is_none() && tool_calls.is_empty() {
            if opts.include_system_messages {
                if let Some(err_msg) = msg_data
                    .get("error")
                    .and_then(Value::as_object)
                    .and_then(|e| e.get("data"))
                    .and_then(Value::as_object)
                    .and_then(|d| d.get("message"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                {
                    content = format!("[Error: {err_msg}]");
                } else {
                    continue;
                }
            } else {
                continue;
            }
        }

        if role == TurnRole::User && first_user_text.is_none() && !content.is_empty() {
            first_user_text = Some(content.clone());
        }

        let model = if role == TurnRole::Assistant {
            msg_data
                .get("modelId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
        } else {
            None
        };
        if let Some(ref m) = model {
            models_set.insert(m.clone());
        }

        let usage = map_zcode_tokens(msg_data.get("tokens").or(step_finish_tokens.as_ref()));
        let created_at = msg_data
            .get("time")
            .and_then(Value::as_object)
            .and_then(|t| t.get("created"))
            .and_then(normalize_timestamp)
            .or_else(|| msg_time_created.as_ref().and_then(normalize_timestamp))
            .unwrap_or_else(now_iso);

        let is_tool_only = content.is_empty() && !tool_calls.is_empty();
        let final_content = if !content.is_empty() {
            content
        } else if !tool_calls.is_empty() {
            let names: Vec<&str> = tool_calls.iter().map(|t| t.name.as_str()).collect();
            format!("[Tool calls: {}]", names.join(", "))
        } else {
            "[Thinking]".to_string()
        };

        seq += 1;
        turns.push(ExportedTurn {
            step_index: Some(seq),
            role,
            turn_type: if is_tool_only {
                TurnType::ToolCall
            } else {
                TurnType::Message
            },
            content: final_content,
            thinking,
            tool_calls,
            model,
            status,
            usage,
            code_provenance: None,
            created_at,
            native_turn_id: Some(msg_id),
            native_parent_turn_id: msg_data
                .get("parentID")
                .and_then(Value::as_str)
                .map(ToString::to_string),
            metadata: None,
        });
    }

    let explicit_title = (!row.title.trim().is_empty())
        .then_some(row.title.trim())
        .or_else(|| v2_task.map(|t| t.title.trim()).filter(|s| !s.is_empty()));

    let archived = match row.time_archived.as_ref() {
        Some(Value::Number(n)) => n.as_i64().unwrap_or(0) > 0,
        Some(Value::Bool(b)) => *b,
        _ => false,
    };

    ParsedZcodeSession {
        session_id: row.id.clone(),
        project_id: if row.project_id.trim().is_empty() {
            "proj_default".to_string()
        } else {
            row.project_id.clone()
        },
        cwd: inferred_cwd,
        title: derive_zcode_title(explicit_title, first_user_text.as_deref(), &row.id),
        turns,
        models_used: models_set.into_iter().collect(),
        first_timestamp: value_to_iso(row.time_created.as_ref()),
        last_timestamp: value_to_iso(row.time_updated.as_ref()),
        parent_id: row
            .parent_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string),
        task_type: row
            .task_type
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "interactive".to_string()),
        archived,
        from_sqlite: true,
    }
}

fn parse_flat_zcode_session_file(
    env: &AdapterEnv,
    file_path: &Path,
    opts: &ExportOptions,
) -> Option<ParsedZcodeSession> {
    let raw_text = fs::read_to_string(file_path).ok()?;
    let trimmed = raw_text.trim();
    if trimmed.is_empty() {
        return None;
    }

    let is_jsonl = file_path
        .file_name()
        .map(|n| n.to_string_lossy().ends_with(".jsonl"))
        .unwrap_or(false);
    let raw_base = file_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "session".to_string());

    let mut session_id = if raw_base.starts_with("sess_") {
        raw_base
    } else {
        format!("sess_{raw_base}")
    };
    let mut cwd: Option<String> = None;
    let mut explicit_title: Option<String> = None;
    let mut first_user_text: Option<String> = None;
    let mut first_ts: Option<String> = None;
    let mut last_ts: Option<String> = None;
    let mut models_set: BTreeSet<String> = BTreeSet::new();
    let mut turns: Vec<ExportedTurn> = Vec::new();
    let mut records: Vec<Map<String, Value>> = Vec::new();

    if is_jsonl {
        for line in trimmed.lines() {
            let l = line.trim();
            if l.is_empty() {
                continue;
            }
            if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(l) {
                records.push(obj);
            }
        }
    } else {
        let Value::Object(parsed) = serde_json::from_str::<Value>(trimmed).ok()? else {
            return None;
        };
        if let Some(s) = parsed
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            session_id = s.to_string();
        }
        if let Some(s) = parsed
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            session_id = s.to_string();
        }
        if let Some(s) = parsed
            .get("directory")
            .or_else(|| parsed.get("cwd"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            cwd = Some(s.to_string());
        }
        if let Some(s) = parsed
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            explicit_title = Some(s.to_string());
        }
        let arr = parsed
            .get("messages")
            .and_then(Value::as_array)
            .or_else(|| parsed.get("turns").and_then(Value::as_array));
        if let Some(items) = arr {
            for item in items {
                if let Some(obj) = item.as_object() {
                    records.push(obj.clone());
                }
            }
        }
    }

    let mut seq: u64 = 0;
    for rec in records {
        if let Some(s) = rec
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            session_id = s.to_string();
        }
        if cwd.is_none() {
            if let Some(s) = rec
                .get("cwd")
                .or_else(|| rec.get("directory"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                cwd = Some(s.to_string());
            }
        }
        if explicit_title.is_none() {
            if let Some(s) = rec
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                explicit_title = Some(s.to_string());
            }
        }

        let role = match rec.get("role").and_then(Value::as_str) {
            Some("user") => TurnRole::User,
            Some("assistant") => TurnRole::Assistant,
            _ => continue,
        };

        let ts = rec
            .get("timestamp")
            .or_else(|| rec.get("createdAt"))
            .or_else(|| rec.get("time_created"))
            .and_then(normalize_timestamp)
            .unwrap_or_else(now_iso);
        if first_ts.is_none() {
            first_ts = Some(ts.clone());
        }
        last_ts = Some(ts.clone());

        let content = rec
            .get("content")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        let thinking = rec
            .get("thinking")
            .or_else(|| rec.get("reasoning"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        let mut tool_calls = Vec::new();
        if let Some(arr) = rec.get("toolCalls").and_then(Value::as_array) {
            for item in arr {
                if let Some(tc_obj) = item.as_object() {
                    if let Some(name) = tc_obj
                        .get("name")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                    {
                        tool_calls.push(ToolCall {
                            id: tc_obj
                                .get("id")
                                .and_then(Value::as_str)
                                .map(ToString::to_string),
                            name: name.to_string(),
                            arguments: tc_obj.get("arguments").cloned(),
                            output: tc_obj.get("output").cloned(),
                            error: tc_obj
                                .get("error")
                                .and_then(Value::as_str)
                                .map(ToString::to_string),
                        });
                    }
                }
            }
        }

        if content.is_empty()
            && thinking.is_none()
            && tool_calls.is_empty()
            && !opts.include_system_messages
        {
            continue;
        }
        if role == TurnRole::User && first_user_text.is_none() && !content.is_empty() {
            first_user_text = Some(content.clone());
        }
        let model = rec
            .get("model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        if let Some(ref m) = model {
            models_set.insert(m.clone());
        }

        let is_tool_only = content.is_empty() && !tool_calls.is_empty();
        let final_content = if !content.is_empty() {
            content
        } else if !tool_calls.is_empty() {
            let names: Vec<&str> = tool_calls.iter().map(|t| t.name.as_str()).collect();
            format!("[Tool calls: {}]", names.join(", "))
        } else {
            "[Thinking]".to_string()
        };

        seq += 1;
        turns.push(ExportedTurn {
            step_index: Some(seq),
            role,
            turn_type: if is_tool_only {
                TurnType::ToolCall
            } else {
                TurnType::Message
            },
            content: final_content,
            thinking,
            tool_calls,
            model,
            status: TurnStatus::Completed,
            usage: None,
            code_provenance: None,
            created_at: ts,
            native_turn_id: None,
            native_parent_turn_id: None,
            metadata: None,
        });
    }

    let mtime_iso = safe_stat_mtime_iso(file_path);
    let project_id = cwd
        .as_deref()
        .map(|c| encode_zcode_project_id(env, Path::new(c)))
        .unwrap_or_else(|| "proj_default".to_string());

    Some(ParsedZcodeSession {
        title: derive_zcode_title(
            explicit_title.as_deref(),
            first_user_text.as_deref(),
            &session_id,
        ),
        session_id,
        project_id,
        cwd,
        turns,
        models_used: models_set.into_iter().collect(),
        first_timestamp: first_ts.unwrap_or_else(|| mtime_iso.clone()),
        last_timestamp: last_ts.unwrap_or(mtime_iso),
        parent_id: None,
        task_type: "interactive".to_string(),
        archived: false,
        from_sqlite: false,
    })
}

fn is_synthetic_tool_placeholder(content: &str) -> bool {
    let trimmed = content.trim();
    (trimmed.starts_with("[Tool call:") || trimmed.starts_with("[Tool calls:"))
        && trimmed.ends_with(']')
}

fn ensure_zcode_cli_schema(conn: &Connection) -> AdapterResult<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS session (
            id text primary key,
            project_id text not null,
            workspace_id text,
            parent_id text,
            slug text not null,
            directory text not null,
            path text,
            title text not null,
            version text not null,
            share_url text,
            summary_additions integer,
            summary_deletions integer,
            summary_files integer,
            summary_diffs text,
            revert text,
            permission text,
            time_created integer not null,
            time_updated integer not null,
            time_compacting integer,
            time_archived integer,
            task_type text not null default 'interactive',
            title_source text not null default 'first_input',
            title_message_id text,
            time_title_updated integer,
            trace_id text
        );
        CREATE INDEX IF NOT EXISTS session_project_idx on session(project_id);
        CREATE INDEX IF NOT EXISTS session_workspace_idx on session(workspace_id);
        CREATE INDEX IF NOT EXISTS session_parent_idx on session(parent_id);
        CREATE TABLE IF NOT EXISTS message (
            id text primary key,
            session_id text not null references session(id) on delete cascade,
            time_created integer not null,
            time_updated integer not null,
            data text not null,
            sequence integer
        );
        CREATE INDEX IF NOT EXISTS message_session_time_created_id_idx
            on message(session_id, time_created, id);
        CREATE TABLE IF NOT EXISTS part (
            id text primary key,
            message_id text not null references message(id) on delete cascade,
            session_id text not null,
            time_created integer not null,
            time_updated integer not null,
            data text not null,
            sequence integer
        );
        CREATE INDEX IF NOT EXISTS part_message_id_id_idx on part(message_id, id);
        CREATE INDEX IF NOT EXISTS part_session_idx on part(session_id);",
    )?;
    Ok(())
}

fn write_zcode_cli_sqlite_session(
    env: &AdapterEnv,
    cli_db_path: &Path,
    session_id: &str,
    target_cwd: &Path,
    snapshot: &HydratedHeadSnapshot,
    force: bool,
) -> AdapterResult<()> {
    if let Some(parent) = cli_db_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut conn = Connection::open(cli_db_path)?;
    let _ = conn.busy_timeout(Duration::from_millis(3000));
    ensure_zcode_cli_schema(&conn)?;

    let existing: Option<String> = conn
        .query_row(
            "SELECT id FROM session WHERE id = ?1",
            [session_id],
            |r| r.get(0),
        )
        .ok();
    if existing.is_some() && !force {
        return Err(AdapterError::RestoreFailed {
            harness: HarnessId::Zcode,
            message: format!(
                "ZCode session \"{session_id}\" already exists in \"{}\". Pass force to overwrite it safely.",
                cli_db_path.display()
            ),
        });
    }

    let created_ms = iso_to_epoch_ms(&snapshot.session.created_at);
    let updated_ms = iso_to_epoch_ms(&snapshot.snapshot.created_at);
    let project_id = encode_zcode_project_id(env, target_cwd);
    let target_cwd_str = target_cwd.to_string_lossy().into_owned();
    let trace_id = Uuid::new_v4().to_string();
    let permission_json = serde_json::to_string(&json!({ "mode": "build" }))?;

    let session_cols = list_sqlite_columns(&conn, "session");
    let candidate_fields: Vec<(&str, Box<dyn ToSql>)> = vec![
        ("id", Box::new(session_id.to_string())),
        ("project_id", Box::new(project_id)),
        ("workspace_id", Box::new(Option::<String>::None)),
        ("parent_id", Box::new(Option::<String>::None)),
        ("slug", Box::new(session_id.to_string())),
        ("directory", Box::new(target_cwd_str.clone())),
        ("path", Box::new(target_cwd_str.clone())),
        ("title", Box::new(snapshot.session.title.clone())),
        ("version", Box::new("0.16.9".to_string())),
        ("permission", Box::new(permission_json)),
        ("time_created", Box::new(created_ms)),
        ("time_updated", Box::new(updated_ms)),
        ("task_type", Box::new("interactive".to_string())),
        ("title_source", Box::new("custom".to_string())),
        ("time_title_updated", Box::new(updated_ms)),
        ("trace_id", Box::new(trace_id)),
    ];

    let mut cols: Vec<&str> = Vec::new();
    let mut values: Vec<Box<dyn ToSql>> = Vec::new();
    for (name, val) in candidate_fields {
        if session_cols.contains(name) {
            cols.push(name);
            values.push(val);
        }
    }

    let placeholders: Vec<String> = (1..=cols.len()).map(|i| format!("?{i}")).collect();
    let updates: Vec<String> = cols
        .iter()
        .filter(|&&c| c != "id")
        .map(|c| format!("{c} = excluded.{c}"))
        .collect();
    let upsert_sql = format!(
        "INSERT INTO session ({}) VALUES ({}) ON CONFLICT(id) DO UPDATE SET {}",
        cols.join(", "),
        placeholders.join(", "),
        updates.join(", ")
    );

    let tx = conn.transaction()?;
    tx.execute("DELETE FROM part WHERE session_id = ?1", [session_id])?;
    tx.execute("DELETE FROM message WHERE session_id = ?1", [session_id])?;

    {
        let param_refs: Vec<&dyn ToSql> = values.iter().map(|b| b.as_ref()).collect();
        tx.execute(&upsert_sql, param_refs.as_slice())?;
    }

    let mut insert_msg = tx.prepare(
        "INSERT INTO message (id, session_id, time_created, time_updated, data, sequence)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )?;
    let mut insert_part = tx.prepare(
        "INSERT INTO part (id, message_id, session_id, time_created, time_updated, data, sequence)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )?;

    let mut msg_seq: i64 = 0;
    let mut last_user_msg_id: Option<String> = None;

    for turn in &snapshot.turns {
        if !matches!(turn.role, TurnRole::User | TurnRole::Assistant) {
            continue;
        }
        let turn_ms = iso_to_epoch_ms(&turn.created_at);
        let msg_id = generate_zcode_entity_id("msg", turn_ms + msg_seq);

        if turn.role == TurnRole::User {
            last_user_msg_id = Some(msg_id.clone());
            let user_data = json!({
                "role": "user",
                "time": { "created": turn_ms },
                "agent": "zcode-agent",
                "contextSnapshot": {
                    "envInfo": { "cwd": target_cwd_str }
                }
            });
            insert_msg.execute(params![
                msg_id,
                session_id,
                turn_ms,
                turn_ms,
                serde_json::to_string(&user_data)?,
                msg_seq,
            ])?;
            let part_id = generate_zcode_entity_id("part", turn_ms);
            let part_data = json!({
                "type": "text",
                "text": turn.content,
                "time": { "start": turn_ms, "end": turn_ms },
            });
            insert_part.execute(params![
                part_id,
                msg_id,
                session_id,
                turn_ms,
                turn_ms,
                serde_json::to_string(&part_data)?,
                0_i64,
            ])?;
            msg_seq += 1;
            continue;
        }

        let tokens_obj = turn.usage.as_ref().map(|u| {
            let input = u.input_tokens.unwrap_or(0);
            let output = u.output_tokens.unwrap_or(0);
            let total = u.total_tokens.unwrap_or(input + output);
            json!({
                "total": total,
                "input": input,
                "output": output,
                "reasoning": 0,
                "cache": {
                    "read": u.cache_read_tokens.unwrap_or(0),
                    "write": 0
                }
            })
        });

        let mut assistant_data = Map::new();
        assistant_data.insert("role".into(), Value::String("assistant".into()));
        assistant_data.insert(
            "time".into(),
            json!({ "created": turn_ms, "completed": turn_ms }),
        );
        if let Some(ref pid) = last_user_msg_id {
            assistant_data.insert("parentID".into(), Value::String(pid.clone()));
        }
        if let Some(ref model) = turn.model {
            assistant_data.insert("modelId".into(), Value::String(model.clone()));
        }
        assistant_data.insert("agent".into(), Value::String("zcode-agent".into()));
        assistant_data.insert(
            "path".into(),
            json!({ "cwd": target_cwd_str, "root": target_cwd_str }),
        );
        if let Some(ref toks) = tokens_obj {
            assistant_data.insert("tokens".into(), toks.clone());
        }
        let finish_reason = if !turn.tool_calls.is_empty() {
            "tool-calls"
        } else {
            "stop"
        };
        assistant_data.insert("finish".into(), Value::String(finish_reason.into()));

        insert_msg.execute(params![
            msg_id,
            session_id,
            turn_ms,
            turn_ms,
            serde_json::to_string(&Value::Object(assistant_data))?,
            msg_seq,
        ])?;

        let mut part_seq: i64 = 0;
        insert_part.execute(params![
            generate_zcode_entity_id("part", turn_ms + part_seq),
            msg_id,
            session_id,
            turn_ms,
            turn_ms,
            serde_json::to_string(&json!({ "type": "step-start" }))?,
            part_seq,
        ])?;
        part_seq += 1;

        if let Some(ref thinking) = turn.thinking {
            if !thinking.trim().is_empty() {
                insert_part.execute(params![
                    generate_zcode_entity_id("part", turn_ms + part_seq),
                    msg_id,
                    session_id,
                    turn_ms,
                    turn_ms,
                    serde_json::to_string(&json!({
                        "type": "reasoning",
                        "text": thinking,
                        "time": { "start": turn_ms, "end": turn_ms },
                    }))?,
                    part_seq,
                ])?;
                part_seq += 1;
            }
        }

        for (idx, tc) in turn.tool_calls.iter().enumerate() {
            let call_id = tc
                .id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| format!("call_{}", &Uuid::new_v4().simple().to_string()[..24]));
            let output_str = match tc.output.as_ref() {
                Some(Value::String(s)) => s.clone(),
                Some(other) if !other.is_null() => serde_json::to_string(other).unwrap_or_default(),
                _ => String::new(),
            };
            let mut state_obj = Map::new();
            state_obj.insert(
                "status".into(),
                Value::String(if tc.error.is_some() {
                    "error".into()
                } else {
                    "completed".into()
                }),
            );
            state_obj.insert(
                "input".into(),
                tc.arguments.clone().unwrap_or_else(|| json!({})),
            );
            state_obj.insert("output".into(), Value::String(output_str));
            if let Some(ref err) = tc.error {
                state_obj.insert("error".into(), Value::String(err.clone()));
            }
            state_obj.insert("title".into(), Value::String(tc.name.clone()));
            state_obj.insert(
                "time".into(),
                json!({ "start": turn_ms, "end": turn_ms }),
            );

            let tool_part = json!({
                "type": "tool",
                "callID": call_id,
                "declarationIndex": idx,
                "tool": tc.name,
                "state": Value::Object(state_obj),
            });
            insert_part.execute(params![
                generate_zcode_entity_id("part", turn_ms + part_seq),
                msg_id,
                session_id,
                turn_ms,
                turn_ms,
                serde_json::to_string(&tool_part)?,
                part_seq,
            ])?;
            part_seq += 1;
        }

        let visible_text =
            if !turn.tool_calls.is_empty() && is_synthetic_tool_placeholder(&turn.content) {
                ""
            } else {
                turn.content.as_str()
            };
        if !visible_text.trim().is_empty() {
            insert_part.execute(params![
                generate_zcode_entity_id("part", turn_ms + part_seq),
                msg_id,
                session_id,
                turn_ms,
                turn_ms,
                serde_json::to_string(&json!({
                    "type": "text",
                    "text": visible_text,
                    "time": { "start": turn_ms, "end": turn_ms },
                }))?,
                part_seq,
            ])?;
            part_seq += 1;
        }

        let mut finish_part = Map::new();
        finish_part.insert("type".into(), Value::String("step-finish".into()));
        finish_part.insert("reason".into(), Value::String(finish_reason.into()));
        finish_part.insert("cost".into(), json!(0));
        if let Some(toks) = tokens_obj {
            finish_part.insert("tokens".into(), toks);
        }
        insert_part.execute(params![
            generate_zcode_entity_id("part", turn_ms + part_seq),
            msg_id,
            session_id,
            turn_ms,
            turn_ms,
            serde_json::to_string(&Value::Object(finish_part))?,
            part_seq,
        ])?;

        msg_seq += 1;
    }

    drop(insert_msg);
    drop(insert_part);
    tx.commit()?;
    Ok(())
}

fn upsert_zcode_v2_task_index(
    v2_tasks_db_path: &Path,
    session_id: &str,
    target_cwd_str: &str,
    snapshot: &HydratedHeadSnapshot,
) -> AdapterResult<()> {
    if let Some(parent) = v2_tasks_db_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let conn = Connection::open(v2_tasks_db_path)?;
    let _ = conn.busy_timeout(Duration::from_millis(3000));
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS tasks (
            workspace_key TEXT NOT NULL,
            workspace_path TEXT NOT NULL,
            workspace_identity TEXT,
            task_id TEXT NOT NULL,
            title TEXT NOT NULL DEFAULT '',
            task_status TEXT,
            provider TEXT,
            mode TEXT NOT NULL DEFAULT 'build',
            model TEXT,
            migration_source TEXT,
            forked_from_task_id TEXT,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL,
            unread_at INTEGER,
            last_unread_at INTEGER NOT NULL DEFAULT 0,
            pinned INTEGER NOT NULL DEFAULT 0,
            archived INTEGER NOT NULL DEFAULT 0,
            deleted INTEGER NOT NULL DEFAULT 0,
            title_overridden INTEGER NOT NULL DEFAULT 0,
            meta_json TEXT NOT NULL DEFAULT '{}',
            searchable_text TEXT NOT NULL DEFAULT '',
            cron_automation_id TEXT,
            off_peak_task_id TEXT,
            PRIMARY KEY (workspace_key, task_id)
        );
        CREATE TABLE IF NOT EXISTS task_group_view_node_orders (
            node_type TEXT NOT NULL,
            node_key TEXT NOT NULL,
            sort_order INTEGER NOT NULL,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL,
            PRIMARY KEY (node_type, node_key)
        );",
    )?;

    let created_ms = iso_to_epoch_ms(&snapshot.session.created_at);
    let updated_ms = iso_to_epoch_ms(&snapshot.snapshot.created_at);
    let last_model = snapshot
        .turns
        .iter()
        .rev()
        .find(|t| t.role == TurnRole::Assistant && t.model.is_some())
        .and_then(|t| t.model.clone());
    let searchable: String = snapshot
        .turns
        .iter()
        .map(|t| t.content.as_str())
        .collect::<Vec<_>>()
        .join("\n")
        .chars()
        .take(4000)
        .collect();

    let mut meta_map = Map::new();
    meta_map.insert("taskId".into(), Value::String(session_id.to_string()));
    meta_map.insert("title".into(), Value::String(snapshot.session.title.clone()));
    meta_map.insert(
        "workspacePath".into(),
        Value::String(target_cwd_str.to_string()),
    );
    meta_map.insert("createdAt".into(), json!(created_ms));
    meta_map.insert("updatedAt".into(), json!(updated_ms));
    meta_map.insert("mode".into(), Value::String("build".into()));
    if let Some(ref m) = last_model {
        meta_map.insert("model".into(), Value::String(m.clone()));
    }
    let meta_json = serde_json::to_string(&Value::Object(meta_map))?;

    conn.execute(
        "INSERT INTO tasks (
            workspace_key, workspace_path, task_id, title, task_status, mode, model,
            created_at, updated_at, archived, deleted, meta_json, searchable_text
        ) VALUES (?1, ?2, ?3, ?4, 'completed', 'build', ?5, ?6, ?7, 0, 0, ?8, ?9)
        ON CONFLICT(workspace_key, task_id) DO UPDATE SET
            workspace_path = excluded.workspace_path,
            title = excluded.title,
            model = excluded.model,
            updated_at = excluded.updated_at,
            deleted = 0,
            meta_json = excluded.meta_json,
            searchable_text = excluded.searchable_text",
        params![
            target_cwd_str,
            target_cwd_str,
            session_id,
            snapshot.session.title,
            last_model,
            created_ms,
            updated_ms,
            meta_json,
            searchable,
        ],
    )?;

    let node_key = serde_json::to_string(&json!([target_cwd_str, session_id]))?;
    conn.execute(
        "INSERT OR IGNORE INTO task_group_view_node_orders (
            node_type, node_key, sort_order, created_at, updated_at
        ) VALUES ('task', ?1, 0, ?2, ?3)",
        params![node_key, created_ms, updated_ms],
    )?;
    Ok(())
}

#[async_trait::async_trait]
impl HarnessAdapter for ZcodeAdapter {
    fn id(&self) -> HarnessId {
        HarnessId::Zcode
    }

    fn display_name(&self) -> &'static str {
        "ZCode"
    }

    async fn detect(&self, env: &AdapterEnv) -> AdapterResult<HarnessDetection> {
        let (zcode_dir, cli_db_path, v2_dir, v2_tasks_db_path) = self.resolve_dirs(env);
        let candidates = [
            cli_db_path,
            zcode_dir.join("cli"),
            v2_tasks_db_path,
            v2_dir,
            zcode_dir.join("sessions"),
            zcode_dir,
        ];
        for cand in candidates {
            if !env.is_tcc_protected(&cand) && cand.exists() {
                return Ok(HarnessDetection {
                    harness: self.id(),
                    display_name: self.display_name().to_string(),
                    detected: true,
                    data_dir: Some(cand),
                    details: None,
                });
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
        let (_, cli_db_path, _, _) = self.resolve_dirs(&env);
        let db_mtime_ms = if !env.is_tcc_protected(&cli_db_path) && cli_db_path.is_file() {
            safe_stat_mtime_ms(&cli_db_path)
        } else {
            None
        };

        let mut summaries = Vec::new();
        for parsed in self.load_all_parsed_sessions(&env, &default_opts) {
            if !filter.include_subagents
                && (parsed.parent_id.is_some() || parsed.task_type == "selection_side_chat")
            {
                continue;
            }
            if parsed.turns.is_empty() {
                continue;
            }
            if let Some(ref target_proj) = filter.project_path {
                let Some(ref cand) = parsed.cwd else {
                    continue;
                };
                if !paths_match_project(&env, cand, target_proj) {
                    continue;
                }
            }
            let updated_mtime_ms = parse_timestamp_ms(&parsed.last_timestamp).or(db_mtime_ms);
            if let (Some(cutoff), Some(actual)) = (filter.modified_after_ms, updated_mtime_ms) {
                if actual < cutoff {
                    continue;
                }
            }

            summaries.push(LiveSessionSummary {
                harness: self.id(),
                conversation_id: parsed.session_id,
                title: parsed.title,
                workspace_paths: parsed.cwd.iter().cloned().collect(),
                project_path: parsed.cwd,
                updated_at: parsed.last_timestamp,
                updated_mtime_ms,
                step_count: Some(parsed.turns.len() as u64),
                status: Some(if parsed.archived {
                    "archived".to_string()
                } else {
                    "idle".to_string()
                }),
                harness_project_id: Some(parsed.project_id),
                parent_conversation_id: parsed.parent_id,
                has_transcript: true,
                has_native_store: parsed.from_sqlite,
            });
        }

        summaries.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        if let Some(limit) = filter.limit.filter(|&l| l > 0) {
            summaries.truncate(limit);
        }
        Ok(summaries)
    }

    async fn export_session(
        &self,
        conversation_id: &str,
        opts: &ExportOptions,
    ) -> AdapterResult<ExportedSession> {
        let env = self.effective_env(opts.env.as_ref());
        let (zcode_dir, cli_db_path, _, _) = self.resolve_dirs(&env);
        if env.is_tcc_protected(&zcode_dir) {
            return Err(AdapterError::TccProtectedPath {
                path: zcode_dir.display().to_string(),
            });
        }
        if env.is_tcc_protected(&cli_db_path) {
            return Err(AdapterError::TccProtectedPath {
                path: cli_db_path.display().to_string(),
            });
        }

        let prefixed = format!("sess_{conversation_id}");
        let matched = self
            .load_all_parsed_sessions(&env, opts)
            .into_iter()
            .find(|s| s.session_id == conversation_id || s.session_id == prefixed);

        let Some(m) = matched else {
            return Err(AdapterError::ConversationNotFound {
                harness: self.id(),
                conversation_id: conversation_id.to_string(),
            });
        };

        let turns = filter_turns_since_step(m.turns, opts.since_step_index);
        let context_md = synthesize_markdown_context(
            self.id(),
            &m.title,
            &m.session_id,
            m.cwd.as_deref(),
            &m.models_used,
            &turns,
        );
        let mut meta = Map::new();
        meta.insert("zcodeProjectId".into(), Value::String(m.project_id));
        meta.insert("zcodeTaskType".into(), Value::String(m.task_type));
        if !m.models_used.is_empty() {
            meta.insert("modelsUsed".into(), json!(m.models_used));
        }

        Ok(ExportedSession {
            harness: self.id(),
            conversation_id: m.session_id,
            title: m.title,
            workspace_paths: m.cwd.iter().cloned().collect(),
            project_path: m.cwd,
            code_commit_sha: None,
            code_branch: None,
            tags: vec!["zcode".to_string()],
            created_at: m.first_timestamp,
            updated_at: m.last_timestamp,
            turns,
            artifacts: Vec::new(),
            context_markdown: Some(context_md),
            metadata: Some(Value::Object(meta)),
        })
    }

    async fn restore_head(
        &self,
        snapshot: &HydratedHeadSnapshot,
        opts: &RestoreOptions,
    ) -> AdapterResult<RestoreResult> {
        let env = self.effective_env(opts.env.as_ref());
        let mut effective_opts = opts.clone();
        effective_opts.env = Some(env.clone());

        if opts.mode == RestoreMode::Handoff || opts.dry_run {
            return create_handoff_restore(
                self.id(),
                self.display_name(),
                snapshot,
                &effective_opts,
                Some(|handoff_path: &Path, target_cwd: &Path| {
                    format!(
                        "cd {} && zcode -p \"Read {} and continue the restored session.\"",
                        shell_quote_double(&target_cwd.to_string_lossy()),
                        handoff_path.display()
                    )
                }),
                None,
            );
        }

        let (zcode_dir, cli_db_path, v2_dir, v2_tasks_db_path) = self.resolve_dirs(&env);
        if env.is_tcc_protected(&zcode_dir) {
            return Err(AdapterError::TccProtectedPath {
                path: zcode_dir.display().to_string(),
            });
        }
        if env.is_tcc_protected(&cli_db_path) {
            return Err(AdapterError::TccProtectedPath {
                path: cli_db_path.display().to_string(),
            });
        }

        let handoff_bundle = materialize_handoff_bundle(&env, snapshot, opts.out_dir.as_deref())?;
        let target_cwd = opts
            .target_project_path
            .as_deref()
            .map(|p| canonicalize_path(&env, p))
            .unwrap_or_else(|| env.home_dir.clone());
        let target_cwd_str = target_cwd.to_string_lossy().into_owned();

        let session_id = if let Some(explicit) = opts.target_conversation_id.as_deref() {
            sanitize_safe_id(explicit)?
        } else {
            let candidate = snapshot
                .head
                .source_conversation_id
                .as_deref()
                .or(snapshot.session.origin_conversation_id.as_deref());
            if snapshot.head.harness == HarnessId::Zcode {
                normalize_zcode_session_id(candidate)
            } else {
                format!("sess_{}", Uuid::new_v4())
            }
        };

        // Pre-check collision before creating backups so a collision error leaves zero side effects
        if !opts.force && cli_db_path.is_file() {
            let collides = with_readonly_sqlite_or_default(&cli_db_path, false, |conn| {
                let tables = list_sqlite_tables(conn);
                if !tables.contains("session") {
                    return Ok(false);
                }
                let exists: Option<String> = conn
                    .query_row(
                        "SELECT id FROM session WHERE id = ?1",
                        [&session_id],
                        |r| r.get(0),
                    )
                    .ok();
                Ok(exists.is_some())
            });
            if collides {
                return Err(AdapterError::RestoreFailed {
                    harness: self.id(),
                    message: format!(
                        "ZCode session \"{session_id}\" already exists in \"{}\". Pass force to overwrite it safely.",
                        cli_db_path.display()
                    ),
                });
            }
        }

        let backup_path = backup_existing_file(&zcode_dir, &cli_db_path, "cli-db", ".sqlite")?;
        write_zcode_cli_sqlite_session(
            &env,
            &cli_db_path,
            &session_id,
            &target_cwd,
            snapshot,
            opts.force,
        )?;

        if !env.is_tcc_protected(&v2_dir)
            && !env.is_tcc_protected(&v2_tasks_db_path)
            && (v2_dir.exists() || v2_tasks_db_path.exists())
        {
            let _ =
                backup_existing_file(&zcode_dir, &v2_tasks_db_path, "v2-tasks-index", ".sqlite");
            upsert_zcode_v2_task_index(&v2_tasks_db_path, &session_id, &target_cwd_str, snapshot)?;
        }

        let launch_command = format!(
            "cd {} && zcode --resume {session_id}",
            shell_quote_double(&target_cwd_str)
        );
        let mut instr = vec![format!(
            "Wrote native ZCode session \"{}\" ({session_id}, {} turn(s)) to: {}",
            snapshot.session.title,
            snapshot.turns.len(),
            cli_db_path.display()
        )];
        if let Some(ref bp) = backup_path {
            instr.push(format!("DB Backup: {}", bp.display()));
        }
        instr.push(format!("Resume natively in ZCode CLI: {launch_command}"));

        Ok(RestoreResult {
            harness: self.id(),
            mode: RestoreMode::Native,
            conversation_id: Some(session_id),
            native_path: Some(cli_db_path),
            backup_path,
            handoff_path: Some(handoff_bundle.handoff_path),
            launch_command: Some(launch_command),
            instructions: instr.join("\n"),
            warnings: Vec::new(),
        })
    }
}
