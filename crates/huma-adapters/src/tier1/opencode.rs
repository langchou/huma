//! Tier 1 Adapter #6: `opencode` (OpenCode).
//!
//! Features:
//! - Honors `XDG_DATA_HOME` (`<xdg_data>/opencode`), `XDG_CONFIG_HOME`, and `OPENCODE_CONFIG_DIR`
//! - Merges all 3 on-disk schemas (highest turn count wins per session ID):
//!   1. SQLite v1 (`opencode.db`: `session`, `message`, `part`, with `parent_id` subagent filtering)
//!   2. SQLite v2 (`opencode.db`: `session_v2`, `session_message`, dynamic column aliases)
//!   3. Legacy JSON storage (`storage/{session,message,part}/`) with strict path-traversal guard
//!      and literal `null`/primitive JSON tolerance
//! - Strictly read-only SQLite access with WAL fallback via `generic::sqlite_driver`
//! - Native restore into `opencode.db` (`session`/`message`/`part`) with collision guard, backup,
//!   and multi-head `target_conversation_id` coexistence, plus portable `RestoreMode::Handoff`

use crate::error::{AdapterError, AdapterResult};
use crate::generic::handoff::{create_handoff_restore, materialize_handoff_bundle};
use crate::generic::message_parser::build_turns_from_generic_records;
use crate::generic::sqlite_driver::{
    is_safe_sql_ident, list_sqlite_columns, list_sqlite_tables, sql_value_to_json,
    with_readonly_sqlite_or_default,
};
use crate::generic::utils::{
    backup_existing_file, derive_session_title, filter_turns_since_step, find_binary, is_safe_id,
    is_safe_path_segment, normalize_timestamp, normalize_usage, now_iso, parse_timestamp_ms,
    paths_match_project, resolve_path_lexical, resolve_xdg_config_home, resolve_xdg_data_home,
    safe_stat_mtime_iso, safe_stat_mtime_ms, sanitize_safe_id, shell_quote_double,
    synthesize_markdown_context, walk_files,
};
use crate::types::{
    AdapterEnv, ExportOptions, ExportedSession, ExportedTurn, HarnessAdapter, HarnessDetection,
    HydratedHeadSnapshot, ListFilter, LiveSessionSummary, RestoreMode, RestoreOptions,
    RestoreResult,
};
use huma_core::ids::HarnessId;
use huma_core::model::{ToolCall, TurnRole, TurnStatus, TurnType};
use rusqlite::{params, Connection};
use serde_json::{json, Map, Value};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;
use uuid::Uuid;

#[derive(Debug, Clone, Default)]
pub struct OpenCodeAdapter {
    pub data_dir_override: Option<PathBuf>,
    pub config_dir_override: Option<PathBuf>,
}

impl OpenCodeAdapter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_data_dir(data_dir: PathBuf) -> Self {
        Self {
            data_dir_override: Some(data_dir),
            config_dir_override: None,
        }
    }

    /// Returns `(data_dir, db_path, storage_dir, config_dir)`.
    pub fn resolve_dirs(&self, env: &AdapterEnv) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
        let data_dir = if let Some(ref custom) = self.data_dir_override {
            custom.clone()
        } else {
            resolve_xdg_data_home(env).join("opencode")
        };
        let db_path = data_dir.join("opencode.db");
        let storage_dir = data_dir.join("storage");
        let config_dir = if let Some(ref custom) = self.config_dir_override {
            custom.clone()
        } else if let Some(cfg_override) = env.env_var("OPENCODE_CONFIG_DIR") {
            resolve_path_lexical(env, cfg_override)
        } else {
            resolve_xdg_config_home(env).join("opencode")
        };
        (data_dir, db_path, storage_dir, config_dir)
    }

    fn load_all_sessions(
        &self,
        env: &AdapterEnv,
        export_opts: &ExportOptions,
    ) -> Vec<ParsedOpenCodeSession> {
        let (_, db_path, storage_dir, _) = self.resolve_dirs(env);
        let mut by_id: HashMap<String, ParsedOpenCodeSession> = HashMap::new();

        let mut merge = |list: Vec<ParsedOpenCodeSession>| {
            for item in list {
                let replace = match by_id.get(&item.session_id) {
                    None => true,
                    Some(prev) => item.turns.len() > prev.turns.len(),
                };
                if replace {
                    by_id.insert(item.session_id.clone(), item);
                }
            }
        };

        if !env.is_tcc_protected(&db_path) && db_path.is_file() {
            let db_sessions =
                with_readonly_sqlite_or_default(&db_path, Vec::new(), |conn| {
                    let mut combined = read_opencode_db_v1(conn, export_opts);
                    combined.extend(read_opencode_db_v2(conn, export_opts));
                    Ok(combined)
                });
            merge(db_sessions);
        }

        let legacy_sess_dir = storage_dir.join("session");
        if !env.is_tcc_protected(&legacy_sess_dir) && legacy_sess_dir.is_dir() {
            merge(read_legacy_opencode_storage(&storage_dir, export_opts));
        }

        by_id.into_values().collect()
    }
}

#[derive(Debug, Clone)]
struct ParsedOpenCodeSession {
    session_id: String,
    cwd: Option<String>,
    title: String,
    parent_id: Option<String>,
    turns: Vec<ExportedTurn>,
    models_used: Vec<String>,
    first_timestamp: String,
    last_timestamp: String,
    from_sqlite: bool,
}

#[derive(Debug, Clone)]
struct RawV1Msg {
    id: String,
    time_created: Option<Value>,
    data: Map<String, Value>,
}

fn format_opencode_model(provider: Option<&str>, model: Option<&str>) -> Option<String> {
    let m = model?.trim();
    if m.is_empty() {
        return None;
    }
    if let Some(p) = provider.map(str::trim).filter(|s| !s.is_empty()) {
        if !m.contains('/') {
            return Some(format!("{p}/{m}"));
        }
    }
    Some(m.to_string())
}

fn split_opencode_model(model: Option<&str>) -> (Option<String>, Option<String>) {
    let Some(trimmed) = model.map(str::trim).filter(|s| !s.is_empty()) else {
        return (None, None);
    };
    if let Some((provider, model_id)) = trimmed.split_once('/') {
        if !provider.is_empty() && !model_id.is_empty() {
            return (Some(provider.to_string()), Some(model_id.to_string()));
        }
    }
    (None, Some(trimmed.to_string()))
}

struct BuiltV1Turns {
    turns: Vec<ExportedTurn>,
    first_user_text: Option<String>,
    models_used: Vec<String>,
    inferred_cwd: Option<String>,
}

fn build_turns_from_v1_messages_and_parts(
    messages: &[RawV1Msg],
    parts_by_msg: &HashMap<String, Vec<Map<String, Value>>>,
    opts: &ExportOptions,
) -> BuiltV1Turns {
    let mut turns: Vec<ExportedTurn> = Vec::new();
    let mut models_set: BTreeSet<String> = BTreeSet::new();
    let mut first_user_text: Option<String> = None;
    let mut inferred_cwd: Option<String> = None;
    let mut seq: u64 = 0;

    for msg in messages {
        let role_str = msg.data.get("role").and_then(Value::as_str);
        let role = match role_str {
            Some("user") => TurnRole::User,
            Some("assistant") => TurnRole::Assistant,
            _ => continue,
        };

        if inferred_cwd.is_none() {
            if let Some(path_obj) = msg.data.get("path").and_then(Value::as_object) {
                inferred_cwd = path_obj
                    .get("cwd")
                    .or_else(|| path_obj.get("root"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
            }
        }

        let parts = parts_by_msg.get(&msg.id);
        let mut text_parts: Vec<String> = Vec::new();
        let mut thinking_parts: Vec<String> = Vec::new();
        let mut tool_calls: Vec<ToolCall> = Vec::new();
        let mut step_finish_tokens: Option<&Value> = None;

        if let Some(part_list) = parts {
            for part in part_list {
                let p_type = part.get("type").and_then(Value::as_str).unwrap_or("");
                match p_type {
                    "text" => {
                        if let Some(t) = part
                            .get("text")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            text_parts.push(t.to_string());
                        }
                    }
                    "reasoning" => {
                        if let Some(t) = part
                            .get("text")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            thinking_parts.push(t.to_string());
                        }
                    }
                    "tool" => {
                        if let Some(tool_name) = part
                            .get("tool")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            let state = part.get("state").and_then(Value::as_object);
                            let out = state
                                .and_then(|s| s.get("output"))
                                .filter(|v| !v.is_null())
                                .cloned();
                            let err = state
                                .and_then(|s| s.get("error"))
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                                .map(ToString::to_string)
                                .or_else(|| {
                                    let is_err_status = state
                                        .and_then(|s| s.get("status"))
                                        .and_then(Value::as_str)
                                        == Some("error");
                                    if is_err_status {
                                        out.as_ref().and_then(Value::as_str).map(ToString::to_string)
                                    } else {
                                        None
                                    }
                                });
                            let args = state
                                .and_then(|s| s.get("input"))
                                .filter(|v| !v.is_null())
                                .cloned();
                            let call_id = part
                                .get("callID")
                                .and_then(Value::as_str)
                                .map(ToString::to_string);

                            if opts.include_tool_results {
                                if let Some(out_str) = out
                                    .as_ref()
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                {
                                    text_parts.push(out_str.to_string());
                                }
                            }

                            tool_calls.push(ToolCall {
                                id: call_id,
                                name: tool_name.to_string(),
                                arguments: args,
                                output: out,
                                error: err,
                            });
                        }
                    }
                    "step-finish" => {
                        if let Some(tokens) = part.get("tokens").filter(|v| v.is_object()) {
                            step_finish_tokens = Some(tokens);
                        }
                    }
                    _ => {}
                }
            }
        }

        let content = text_parts.join("\n\n").trim().to_string();
        let thinking = if thinking_parts.is_empty() {
            None
        } else {
            Some(thinking_parts.join("\n\n"))
        };
        if content.is_empty() && thinking.is_none() && tool_calls.is_empty() {
            continue;
        }

        if role == TurnRole::User && first_user_text.is_none() && !content.is_empty() {
            first_user_text = Some(content.clone());
        }

        let model = if role == TurnRole::Assistant {
            let provider = msg
                .data
                .get("providerID")
                .or_else(|| msg.data.get("providerId"))
                .and_then(Value::as_str);
            let model_id = msg
                .data
                .get("modelID")
                .or_else(|| msg.data.get("modelId"))
                .and_then(Value::as_str);
            format_opencode_model(provider, model_id)
        } else {
            None
        };
        if let Some(ref m) = model {
            models_set.insert(m.clone());
        }

        let usage = if role == TurnRole::Assistant {
            msg.data
                .get("tokens")
                .and_then(normalize_usage)
                .or_else(|| step_finish_tokens.and_then(normalize_usage))
        } else {
            None
        };

        let ts = msg
            .data
            .get("time")
            .and_then(Value::as_object)
            .and_then(|t| t.get("created"))
            .and_then(normalize_timestamp)
            .or_else(|| msg.time_created.as_ref().and_then(normalize_timestamp))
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
            status: TurnStatus::Completed,
            usage,
            code_provenance: None,
            created_at: ts,
            native_turn_id: Some(msg.id.clone()),
            native_parent_turn_id: None,
            metadata: None,
        });
    }

    BuiltV1Turns {
        turns,
        first_user_text,
        models_used: models_set.into_iter().collect(),
        inferred_cwd,
    }
}

fn col_or_null(cols: &HashSet<String>, name: &str) -> String {
    if is_safe_sql_ident(name) && cols.contains(name) {
        name.to_string()
    } else {
        format!("NULL AS {name}")
    }
}

fn pick_alias(cols: &HashSet<String>, candidates: &[&str], alias: &str) -> String {
    for c in candidates {
        if is_safe_sql_ident(c) && cols.contains(*c) {
            return format!("{c} AS {alias}");
        }
    }
    format!("NULL AS {alias}")
}

struct RawDbSessionRow {
    id: String,
    cwd: Option<String>,
    title: Option<String>,
    parent_id: Option<String>,
    time_created: Value,
    time_updated: Value,
}

fn read_opencode_db_v1(conn: &Connection, opts: &ExportOptions) -> Vec<ParsedOpenCodeSession> {
    let tables = list_sqlite_tables(conn);
    if !tables.contains("session") || !tables.contains("message") {
        return Vec::new();
    }

    let sess_cols = list_sqlite_columns(conn, "session");
    if !sess_cols.contains("id") {
        return Vec::new();
    }
    let msg_cols = list_sqlite_columns(conn, "message");
    if !msg_cols.contains("id") || !msg_cols.contains("session_id") {
        return Vec::new();
    }
    let has_part = tables.contains("part");
    let part_cols = if has_part {
        list_sqlite_columns(conn, "part")
    } else {
        HashSet::new()
    };

    let sess_sql = format!(
        "SELECT id, {}, {}, {}, {}, {} FROM session",
        col_or_null(&sess_cols, "directory"),
        col_or_null(&sess_cols, "title"),
        col_or_null(&sess_cols, "parent_id"),
        col_or_null(&sess_cols, "time_created"),
        col_or_null(&sess_cols, "time_updated"),
    );

    let Ok(mut stmt) = conn.prepare(&sess_sql) else {
        return Vec::new();
    };
    let Ok(mut rows) = stmt.query([]) else {
        return Vec::new();
    };

    let mut session_rows: Vec<RawDbSessionRow> = Vec::new();
    while let Ok(Some(row)) = rows.next() {
        let id = match row.get_ref(0).ok().map(sql_value_to_json) {
            Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
            Some(Value::Number(n)) => n.to_string(),
            _ => continue,
        };
        let directory = row
            .get_ref(1)
            .ok()
            .map(sql_value_to_json)
            .and_then(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string));
        let title = row
            .get_ref(2)
            .ok()
            .map(sql_value_to_json)
            .and_then(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string));
        let parent_id = row
            .get_ref(3)
            .ok()
            .map(sql_value_to_json)
            .and_then(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string));
        let time_created = row.get_ref(4).ok().map(sql_value_to_json).unwrap_or(Value::Null);
        let time_updated = row.get_ref(5).ok().map(sql_value_to_json).unwrap_or(Value::Null);
        session_rows.push(RawDbSessionRow {
            id,
            cwd: directory,
            title,
            parent_id,
            time_created,
            time_updated,
        });
    }

    let msg_order = if msg_cols.contains("time_created") {
        "time_created ASC, id ASC"
    } else {
        "id ASC"
    };
    let msg_sql = format!(
        "SELECT id, {}, {} FROM message WHERE session_id = ?1 ORDER BY {msg_order}",
        col_or_null(&msg_cols, "time_created"),
        col_or_null(&msg_cols, "data"),
    );

    let part_sql = if has_part && part_cols.contains("message_id") && part_cols.contains("data") {
        let part_order = if part_cols.contains("time_created") {
            "time_created ASC, id ASC"
        } else if part_cols.contains("id") {
            "id ASC"
        } else {
            "rowid ASC"
        };
        let where_clause = if part_cols.contains("session_id") {
            "WHERE session_id = ?1"
        } else {
            "WHERE message_id IN (SELECT id FROM message WHERE session_id = ?1)"
        };
        Some(format!(
            "SELECT message_id, data FROM part {where_clause} ORDER BY {part_order}"
        ))
    } else {
        None
    };

    let mut results = Vec::new();
    for RawDbSessionRow {
        id: sess_id,
        cwd: directory,
        title: explicit_title,
        parent_id,
        time_created,
        time_updated,
    } in session_rows
    {
        let mut parsed_msgs: Vec<RawV1Msg> = Vec::new();
        if let Ok(mut m_stmt) = conn.prepare(&msg_sql) {
            if let Ok(mut m_rows) = m_stmt.query([&sess_id]) {
                while let Ok(Some(m_row)) = m_rows.next() {
                    let mid = match m_row.get_ref(0).ok().map(sql_value_to_json) {
                        Some(Value::String(s)) if !s.is_empty() => s,
                        Some(Value::Number(n)) => n.to_string(),
                        _ => continue,
                    };
                    let m_tc = m_row.get_ref(1).ok().map(sql_value_to_json);
                    let m_data_str = match m_row.get_ref(2).ok().map(sql_value_to_json) {
                        Some(Value::String(s)) => s,
                        _ => continue,
                    };
                    if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&m_data_str) {
                        parsed_msgs.push(RawV1Msg {
                            id: mid,
                            time_created: m_tc,
                            data: obj,
                        });
                    }
                }
            }
        }

        let mut parts_by_msg: HashMap<String, Vec<Map<String, Value>>> = HashMap::new();
        if let Some(ref psql) = part_sql {
            if let Ok(mut p_stmt) = conn.prepare(psql) {
                if let Ok(mut p_rows) = p_stmt.query([&sess_id]) {
                    while let Ok(Some(p_row)) = p_rows.next() {
                        let mid = match p_row.get_ref(0).ok().map(sql_value_to_json) {
                            Some(Value::String(s)) if !s.is_empty() => s,
                            Some(Value::Number(n)) => n.to_string(),
                            _ => continue,
                        };
                        let p_data_str = match p_row.get_ref(1).ok().map(sql_value_to_json) {
                            Some(Value::String(s)) => s,
                            _ => continue,
                        };
                        if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&p_data_str) {
                            parts_by_msg.entry(mid).or_default().push(obj);
                        }
                    }
                }
            }
        }

        let built = build_turns_from_v1_messages_and_parts(&parsed_msgs, &parts_by_msg, opts);
        let fallback_now = now_iso();
        let first_ts = normalize_timestamp(&time_created)
            .or_else(|| built.turns.first().map(|t| t.created_at.clone()))
            .unwrap_or(fallback_now);
        let last_ts = normalize_timestamp(&time_updated)
            .or_else(|| built.turns.last().map(|t| t.created_at.clone()))
            .unwrap_or_else(|| first_ts.clone());

        let cwd = directory.or(built.inferred_cwd);
        let title = derive_session_title(
            &[explicit_title.as_deref(), built.first_user_text.as_deref()],
            "OpenCode",
            &sess_id,
        );

        results.push(ParsedOpenCodeSession {
            session_id: sess_id,
            cwd,
            title,
            parent_id,
            turns: built.turns,
            models_used: built.models_used,
            first_timestamp: first_ts,
            last_timestamp: last_ts,
            from_sqlite: true,
        });
    }

    results
}

fn read_opencode_db_v2(conn: &Connection, opts: &ExportOptions) -> Vec<ParsedOpenCodeSession> {
    let tables = list_sqlite_tables(conn);
    if !tables.contains("session_v2") || !tables.contains("session_message") {
        return Vec::new();
    }

    let sess_cols = list_sqlite_columns(conn, "session_v2");
    if !sess_cols.contains("id") {
        return Vec::new();
    }
    let msg_cols = list_sqlite_columns(conn, "session_message");
    if !msg_cols.contains("session_id") {
        return Vec::new();
    }

    let sess_sql = format!(
        "SELECT id, {}, {}, {}, {}, {} FROM session_v2",
        pick_alias(&sess_cols, &["directory", "cwd", "workspace_path"], "cwd"),
        pick_alias(&sess_cols, &["title", "name"], "title"),
        pick_alias(&sess_cols, &["parent_id", "parent_session_id"], "parent_id"),
        pick_alias(&sess_cols, &["time_created", "created_at"], "created_at"),
        pick_alias(&sess_cols, &["time_updated", "updated_at"], "updated_at"),
    );

    let Ok(mut stmt) = conn.prepare(&sess_sql) else {
        return Vec::new();
    };
    let Ok(mut rows) = stmt.query([]) else {
        return Vec::new();
    };

    let mut session_rows: Vec<RawDbSessionRow> = Vec::new();
    while let Ok(Some(row)) = rows.next() {
        let id = match row.get_ref(0).ok().map(sql_value_to_json) {
            Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
            Some(Value::Number(n)) => n.to_string(),
            _ => continue,
        };
        let cwd = row
            .get_ref(1)
            .ok()
            .map(sql_value_to_json)
            .and_then(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string));
        let title = row
            .get_ref(2)
            .ok()
            .map(sql_value_to_json)
            .and_then(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string));
        let parent_id = row
            .get_ref(3)
            .ok()
            .map(sql_value_to_json)
            .and_then(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string));
        let created_at = row.get_ref(4).ok().map(sql_value_to_json).unwrap_or(Value::Null);
        let updated_at = row.get_ref(5).ok().map(sql_value_to_json).unwrap_or(Value::Null);
        session_rows.push(RawDbSessionRow {
            id,
            cwd,
            title,
            parent_id,
            time_created: created_at,
            time_updated: updated_at,
        });
    }

    let id_tie = if msg_cols.contains("id") { ", id ASC" } else { "" };
    let order_col = if msg_cols.contains("seq") {
        format!("seq ASC{id_tie}")
    } else if msg_cols.contains("time_created") {
        format!("time_created ASC{id_tie}")
    } else if msg_cols.contains("created_at") {
        format!("created_at ASC{id_tie}")
    } else {
        "rowid ASC".to_string()
    };

    let msg_sql = format!(
        "SELECT {}, {}, {}, {}, {} FROM session_message WHERE session_id = ?1 ORDER BY {order_col}",
        pick_alias(&msg_cols, &["role"], "role"),
        pick_alias(&msg_cols, &["content", "text", "parts"], "content"),
        pick_alias(&msg_cols, &["data", "payload", "metadata"], "data"),
        pick_alias(&msg_cols, &["model", "model_id"], "model"),
        pick_alias(
            &msg_cols,
            &["time_created", "created_at", "timestamp"],
            "created_at"
        ),
    );

    let mut results = Vec::new();
    for RawDbSessionRow {
        id: sess_id,
        cwd,
        title: explicit_title,
        parent_id,
        time_created: created_at,
        time_updated: updated_at,
    } in session_rows
    {
        let mut generic_records: Vec<Value> = Vec::new();
        if let Ok(mut m_stmt) = conn.prepare(&msg_sql) {
            if let Ok(mut m_rows) = m_stmt.query([&sess_id]) {
                while let Ok(Some(m_row)) = m_rows.next() {
                    let role = m_row.get_ref(0).ok().map(sql_value_to_json).unwrap_or(Value::Null);
                    let content = m_row.get_ref(1).ok().map(sql_value_to_json).unwrap_or(Value::Null);
                    let data = m_row.get_ref(2).ok().map(sql_value_to_json).unwrap_or(Value::Null);
                    let model = m_row.get_ref(3).ok().map(sql_value_to_json).unwrap_or(Value::Null);
                    let ts = m_row.get_ref(4).ok().map(sql_value_to_json).unwrap_or(Value::Null);

                    let mut rec = Map::new();
                    if let Value::String(ref raw_data) = data {
                        if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(raw_data) {
                            rec.extend(obj);
                        }
                    }
                    if !rec.contains_key("role") && !role.is_null() {
                        rec.insert("role".to_string(), role);
                    }
                    if !rec.contains_key("content") && !content.is_null() {
                        let resolved_content = if let Value::String(ref s) = content {
                            match serde_json::from_str::<Value>(s) {
                                Ok(v @ (Value::Array(_) | Value::Object(_))) => v,
                                _ => content.clone(),
                            }
                        } else {
                            content.clone()
                        };
                        rec.insert("content".to_string(), resolved_content);
                    }
                    if !rec.contains_key("model") && !model.is_null() {
                        rec.insert("model".to_string(), model);
                    }
                    if !rec.contains_key("timestamp")
                        && !rec.contains_key("createdAt")
                        && !ts.is_null()
                    {
                        rec.insert("timestamp".to_string(), ts);
                    }
                    generic_records.push(Value::Object(rec));
                }
            }
        }

        let built = build_turns_from_generic_records(HarnessId::Opencode, &generic_records, opts);
        let fallback_now = now_iso();
        let first_ts = normalize_timestamp(&created_at)
            .or(built.first_timestamp)
            .unwrap_or(fallback_now);
        let last_ts = normalize_timestamp(&updated_at)
            .or(built.last_timestamp)
            .unwrap_or_else(|| first_ts.clone());

        let title = derive_session_title(
            &[explicit_title.as_deref(), built.first_user_text.as_deref()],
            "OpenCode",
            &sess_id,
        );

        results.push(ParsedOpenCodeSession {
            session_id: sess_id,
            cwd,
            title,
            parent_id,
            turns: built.turns,
            models_used: built.models_used,
            first_timestamp: first_ts,
            last_timestamp: last_ts,
            from_sqlite: true,
        });
    }

    results
}

/// Strictly validates a single path segment (`sessionId` or `messageId`) under `root_dir`,
/// blocking empty strings, `.`, `..`, `/`, `\`, `\0`, and any path escaping `root_dir`.
pub fn resolve_safe_child_dir(root_dir: &Path, raw_id: &str) -> Option<PathBuf> {
    let id = raw_id.trim();
    if !is_safe_path_segment(id) {
        return None;
    }
    let candidate = root_dir.join(id);
    if candidate.parent() != Some(root_dir) {
        return None;
    }
    Some(candidate)
}

fn read_legacy_opencode_storage(
    storage_dir: &Path,
    opts: &ExportOptions,
) -> Vec<ParsedOpenCodeSession> {
    let session_dir = storage_dir.join("session");
    if !session_dir.is_dir() {
        return Vec::new();
    }

    let session_files = walk_files(&session_dir, 5, |_, name| name.ends_with(".json"));
    let message_root = storage_dir.join("message");
    let part_root = storage_dir.join("part");
    let mut results = Vec::new();

    for s_file in session_files {
        let Ok(raw) = fs::read_to_string(&s_file) else {
            continue;
        };
        let Ok(Value::Object(sess_obj)) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let Some(session_id) = sess_obj
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
        else {
            continue;
        };

        let Some(msg_dir) = resolve_safe_child_dir(&message_root, &session_id) else {
            continue;
        };

        let msg_files = if msg_dir.is_dir() {
            walk_files(&msg_dir, 3, |_, name| name.ends_with(".json"))
        } else {
            Vec::new()
        };

        let mut parsed_msgs: Vec<RawV1Msg> = Vec::new();
        for m_file in msg_files {
            let Ok(m_raw) = fs::read_to_string(&m_file) else {
                continue;
            };
            let Ok(Value::Object(m_obj)) = serde_json::from_str::<Value>(&m_raw) else {
                continue;
            };
            let Some(raw_mid) = m_obj.get("id").and_then(Value::as_str) else {
                continue;
            };
            if resolve_safe_child_dir(&part_root, raw_mid).is_none() {
                continue;
            }
            let time_created = m_obj
                .get("time")
                .and_then(Value::as_object)
                .and_then(|t| t.get("created"))
                .cloned();
            parsed_msgs.push(RawV1Msg {
                id: raw_mid.trim().to_string(),
                time_created,
                data: m_obj,
            });
        }

        parsed_msgs.sort_by(|a, b| {
            let ta = a
                .time_created
                .as_ref()
                .and_then(normalize_timestamp)
                .unwrap_or_default();
            let tb = b
                .time_created
                .as_ref()
                .and_then(normalize_timestamp)
                .unwrap_or_default();
            ta.cmp(&tb).then_with(|| a.id.cmp(&b.id))
        });

        let mut parts_by_msg: HashMap<String, Vec<Map<String, Value>>> = HashMap::new();
        for m in &parsed_msgs {
            let Some(p_dir) = resolve_safe_child_dir(&part_root, &m.id) else {
                continue;
            };
            if !p_dir.is_dir() {
                continue;
            }
            let p_files = walk_files(&p_dir, 2, |_, name| name.ends_with(".json"));
            let mut parts = Vec::new();
            for p_file in p_files {
                let Ok(p_raw) = fs::read_to_string(&p_file) else {
                    continue;
                };
                if let Ok(Value::Object(p_obj)) = serde_json::from_str::<Value>(&p_raw) {
                    parts.push(p_obj);
                }
            }
            parts_by_msg.insert(m.id.clone(), parts);
        }

        let built = build_turns_from_v1_messages_and_parts(&parsed_msgs, &parts_by_msg, opts);
        let time_obj = sess_obj.get("time").and_then(Value::as_object);
        let mtime_iso = safe_stat_mtime_iso(&s_file);
        let first_ts = time_obj
            .and_then(|t| t.get("created"))
            .and_then(normalize_timestamp)
            .or_else(|| built.turns.first().map(|t| t.created_at.clone()))
            .unwrap_or_else(|| mtime_iso.clone());
        let last_ts = time_obj
            .and_then(|t| t.get("updated"))
            .and_then(normalize_timestamp)
            .or_else(|| built.turns.last().map(|t| t.created_at.clone()))
            .unwrap_or(mtime_iso);

        let cwd = sess_obj
            .get("directory")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or(built.inferred_cwd);
        let title_str = sess_obj
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let parent_id = sess_obj
            .get("parentID")
            .or_else(|| sess_obj.get("parent_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        let title = derive_session_title(
            &[title_str, built.first_user_text.as_deref()],
            "OpenCode",
            &session_id,
        );

        results.push(ParsedOpenCodeSession {
            session_id,
            cwd,
            title,
            parent_id,
            turns: built.turns,
            models_used: built.models_used,
            first_timestamp: first_ts,
            last_timestamp: last_ts,
            from_sqlite: false,
        });
    }

    results
}

fn is_synthetic_tool_placeholder(content: &str, tool_calls: &[ToolCall]) -> bool {
    if tool_calls.is_empty() {
        return false;
    }
    let trimmed = content.trim();
    (trimmed.starts_with("[Tool call") && trimmed.ends_with(']')) || trimmed == "[Thinking]"
}

fn write_opencode_native_sqlite(
    data_dir: &Path,
    db_path: &Path,
    session_id: &str,
    target_cwd: &str,
    snapshot: &HydratedHeadSnapshot,
    force: bool,
) -> AdapterResult<Option<PathBuf>> {
    // Collision check before mutating DB
    if db_path.is_file() && !force {
        let already_exists = with_readonly_sqlite_or_default(db_path, false, |conn| {
            let tables = list_sqlite_tables(conn);
            if !tables.contains("session") {
                return Ok(false);
            }
            let count: i64 = conn
                .query_row(
                    "SELECT count(*) FROM session WHERE id = ?1",
                    [session_id],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            Ok(count > 0)
        });
        if already_exists {
            return Err(AdapterError::RestoreFailed {
                harness: HarnessId::Opencode,
                message: format!(
                    "OpenCode session \"{session_id}\" already exists in \"{}\". Pass force to overwrite it safely.",
                    db_path.display()
                ),
            });
        }
    }

    let backup_path = backup_existing_file(data_dir, db_path, "opencode", ".db")?;

    fs::create_dir_all(data_dir)?;
    let mut conn = Connection::open(db_path)?;
    let _ = conn.busy_timeout(Duration::from_millis(3000));
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS session (
            id           TEXT PRIMARY KEY,
            directory    TEXT,
            title        TEXT,
            parent_id    TEXT,
            time_created INTEGER,
            time_updated INTEGER
        );
        CREATE TABLE IF NOT EXISTS message (
            id           TEXT PRIMARY KEY,
            session_id   TEXT NOT NULL,
            time_created INTEGER,
            data         TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS part (
            id           TEXT PRIMARY KEY,
            message_id   TEXT NOT NULL,
            session_id   TEXT,
            time_created INTEGER,
            data         TEXT NOT NULL
        );",
    )?;

    let created_ms = parse_timestamp_ms(&snapshot.session.created_at)
        .unwrap_or_else(|| chrono::Utc::now().timestamp_millis());
    let updated_ms = parse_timestamp_ms(&snapshot.snapshot.created_at).unwrap_or(created_ms);

    let sess_cols = list_sqlite_columns(&conn, "session");
    let part_cols = list_sqlite_columns(&conn, "part");
    let part_has_session_id = part_cols.contains("session_id");
    let part_has_time_created = part_cols.contains("time_created");

    let tx = conn.transaction()?;

    // Dynamic column upsert on `session` so pre-existing schemas with extra/missing columns survive
    let mut cols: Vec<&str> = Vec::new();
    let mut vals: Vec<rusqlite::types::Value> = Vec::new();
    let candidates: [(&str, rusqlite::types::Value); 6] = [
        ("id", rusqlite::types::Value::Text(session_id.to_string())),
        (
            "directory",
            rusqlite::types::Value::Text(target_cwd.to_string()),
        ),
        (
            "title",
            rusqlite::types::Value::Text(snapshot.session.title.clone()),
        ),
        ("parent_id", rusqlite::types::Value::Null),
        ("time_created", rusqlite::types::Value::Integer(created_ms)),
        ("time_updated", rusqlite::types::Value::Integer(updated_ms)),
    ];
    for (col_name, val) in candidates {
        if sess_cols.contains(col_name) {
            cols.push(col_name);
            vals.push(val);
        }
    }
    let placeholders: Vec<&str> = cols.iter().map(|_| "?").collect();
    let updates: Vec<String> = cols
        .iter()
        .filter(|&&c| c != "id")
        .map(|c| format!("{c} = excluded.{c}"))
        .collect();
    let upsert_sql = if updates.is_empty() {
        format!(
            "INSERT OR IGNORE INTO session ({}) VALUES ({})",
            cols.join(", "),
            placeholders.join(", ")
        )
    } else {
        format!(
            "INSERT INTO session ({}) VALUES ({}) ON CONFLICT(id) DO UPDATE SET {}",
            cols.join(", "),
            placeholders.join(", "),
            updates.join(", ")
        )
    };
    tx.execute(&upsert_sql, rusqlite::params_from_iter(vals))?;

    // Clear prior messages/parts for this session_id only (preserves all sibling heads)
    if part_has_session_id {
        tx.execute("DELETE FROM part WHERE session_id = ?1", [session_id])?;
    } else {
        tx.execute(
            "DELETE FROM part WHERE message_id IN (SELECT id FROM message WHERE session_id = ?1)",
            [session_id],
        )?;
    }
    tx.execute("DELETE FROM message WHERE session_id = ?1", [session_id])?;

    for (turn_idx, turn) in snapshot.turns.iter().enumerate() {
        if !matches!(turn.role, TurnRole::User | TurnRole::Assistant) {
            continue;
        }
        let turn_ms = parse_timestamp_ms(&turn.created_at)
            .unwrap_or_else(|| created_ms + (turn_idx as i64) * 1000);
        let msg_id = format!("msg_{}", Uuid::new_v4().simple());

        let (provider_id, model_id) = if turn.role == TurnRole::Assistant {
            split_opencode_model(turn.model.as_deref())
        } else {
            (None, None)
        };

        let mut msg_data = Map::new();
        msg_data.insert("id".to_string(), Value::String(msg_id.clone()));
        msg_data.insert("sessionID".to_string(), Value::String(session_id.to_string()));
        msg_data.insert(
            "role".to_string(),
            Value::String(turn.role.as_str().to_string()),
        );
        if let Some(p) = provider_id {
            msg_data.insert("providerID".to_string(), Value::String(p));
        }
        if let Some(m) = model_id {
            msg_data.insert("modelID".to_string(), Value::String(m));
        }
        msg_data.insert("time".to_string(), json!({ "created": turn_ms }));
        msg_data.insert("path".to_string(), json!({ "cwd": target_cwd }));
        if let Some(ref usage) = turn.usage {
            let mut tok = Map::new();
            if let Some(i) = usage.input_tokens {
                tok.insert("input".to_string(), json!(i));
            }
            if let Some(o) = usage.output_tokens {
                tok.insert("output".to_string(), json!(o));
            }
            if let Some(c) = usage.cache_read_tokens {
                tok.insert("cache".to_string(), json!({ "read": c }));
            }
            if let Some(t) = usage.total_tokens {
                tok.insert("total".to_string(), json!(t));
            }
            msg_data.insert("tokens".to_string(), Value::Object(tok));
        }

        let msg_json = serde_json::to_string(&Value::Object(msg_data))?;
        tx.execute(
            "INSERT INTO message (id, session_id, time_created, data) VALUES (?1, ?2, ?3, ?4)",
            params![msg_id, session_id, turn_ms, msg_json],
        )?;

        let mut part_payloads: Vec<Value> = Vec::new();
        if let Some(ref thinking) = turn.thinking {
            if !thinking.trim().is_empty() {
                part_payloads.push(json!({
                    "type": "reasoning",
                    "text": thinking.trim(),
                }));
            }
        }

        let visible_text = if is_synthetic_tool_placeholder(&turn.content, &turn.tool_calls) {
            ""
        } else {
            turn.content.trim()
        };
        if !visible_text.is_empty() {
            part_payloads.push(json!({
                "type": "text",
                "text": visible_text,
            }));
        }

        for (tc_idx, tc) in turn.tool_calls.iter().enumerate() {
            let call_id = tc
                .id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| format!("call_{}_{}", turn_idx + 1, tc_idx + 1));
            let status = if tc.error.is_some() {
                "error"
            } else {
                "completed"
            };
            let mut state_map = Map::new();
            state_map.insert("status".to_string(), Value::String(status.to_string()));
            if let Some(ref args) = tc.arguments {
                state_map.insert("input".to_string(), args.clone());
            }
            if let Some(ref out) = tc.output {
                state_map.insert("output".to_string(), out.clone());
            }
            if let Some(ref err) = tc.error {
                state_map.insert("error".to_string(), Value::String(err.clone()));
            }
            part_payloads.push(json!({
                "type": "tool",
                "tool": tc.name,
                "callID": call_id,
                "state": Value::Object(state_map),
            }));
        }

        if part_payloads.is_empty() && !turn.content.trim().is_empty() {
            part_payloads.push(json!({
                "type": "text",
                "text": turn.content.trim(),
            }));
        }

        for (p_idx, mut payload) in part_payloads.into_iter().enumerate() {
            let part_id = format!("prt_{}", Uuid::new_v4().simple());
            if let Some(obj) = payload.as_object_mut() {
                obj.insert("id".to_string(), Value::String(part_id.clone()));
                obj.insert("messageID".to_string(), Value::String(msg_id.clone()));
                obj.insert("sessionID".to_string(), Value::String(session_id.to_string()));
            }
            let part_json = serde_json::to_string(&payload)?;
            let part_ts = turn_ms + (p_idx as i64);
            if part_has_session_id && part_has_time_created {
                tx.execute(
                    "INSERT INTO part (id, message_id, session_id, time_created, data) VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![part_id, msg_id, session_id, part_ts, part_json],
                )?;
            } else if part_has_session_id {
                tx.execute(
                    "INSERT INTO part (id, message_id, session_id, data) VALUES (?1, ?2, ?3, ?4)",
                    params![part_id, msg_id, session_id, part_json],
                )?;
            } else {
                tx.execute(
                    "INSERT INTO part (id, message_id, data) VALUES (?1, ?2, ?3)",
                    params![part_id, msg_id, part_json],
                )?;
            }
        }
    }

    tx.commit()?;
    Ok(backup_path)
}

#[async_trait::async_trait]
impl HarnessAdapter for OpenCodeAdapter {
    fn id(&self) -> HarnessId {
        HarnessId::Opencode
    }

    fn display_name(&self) -> &'static str {
        "OpenCode"
    }

    async fn detect(&self, env: &AdapterEnv) -> AdapterResult<HarnessDetection> {
        let (_, db_path, storage_dir, config_dir) = self.resolve_dirs(env);
        if !env.is_tcc_protected(&db_path) && db_path.is_file() {
            return Ok(HarnessDetection {
                harness: self.id(),
                display_name: self.display_name().to_string(),
                detected: true,
                data_dir: Some(db_path),
                details: None,
            });
        }
        let legacy_sess_dir = storage_dir.join("session");
        if !env.is_tcc_protected(&legacy_sess_dir) && legacy_sess_dir.is_dir() {
            return Ok(HarnessDetection {
                harness: self.id(),
                display_name: self.display_name().to_string(),
                detected: true,
                data_dir: Some(storage_dir),
                details: None,
            });
        }
        if !env.is_tcc_protected(&config_dir) && config_dir.exists() {
            return Ok(HarnessDetection {
                harness: self.id(),
                display_name: self.display_name().to_string(),
                detected: true,
                data_dir: Some(config_dir),
                details: None,
            });
        }
        if let Some(bin) = find_binary("opencode", env) {
            return Ok(HarnessDetection {
                harness: self.id(),
                display_name: self.display_name().to_string(),
                detected: true,
                data_dir: Some(bin),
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
        let env = filter.effective_env();
        let default_opts = ExportOptions {
            env: Some(env.clone()),
            include_tool_results: false,
            include_system_messages: false,
            include_native_mirror: false,
            include_full_transcript: false,
            since_step_index: None,
        };
        let (_, db_path, _, _) = self.resolve_dirs(&env);
        let db_mtime_ms = if !env.is_tcc_protected(&db_path) && db_path.is_file() {
            safe_stat_mtime_ms(&db_path)
        } else {
            None
        };

        let sessions = self.load_all_sessions(&env, &default_opts);
        let mut summaries = Vec::new();

        for s in sessions {
            if !filter.include_subagents && s.parent_id.is_some() {
                continue;
            }
            if s.turns.is_empty() {
                continue;
            }
            if let Some(ref target_proj) = filter.project_path {
                let Some(ref cand) = s.cwd else {
                    continue;
                };
                if !paths_match_project(&env, cand, target_proj) {
                    continue;
                }
            }
            let updated_mtime_ms = parse_timestamp_ms(&s.last_timestamp).or(db_mtime_ms);
            if let (Some(cutoff), Some(actual)) = (filter.modified_after_ms, updated_mtime_ms) {
                if actual < cutoff {
                    continue;
                }
            }

            summaries.push(LiveSessionSummary {
                harness: self.id(),
                conversation_id: s.session_id,
                title: s.title,
                workspace_paths: s.cwd.iter().cloned().collect(),
                project_path: s.cwd,
                updated_at: s.last_timestamp,
                updated_mtime_ms,
                step_count: Some(s.turns.len() as u64),
                status: None,
                harness_project_id: None,
                parent_conversation_id: s.parent_id,
                has_transcript: true,
                has_native_store: s.from_sqlite,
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
        let env = opts.effective_env();
        let matched = self
            .load_all_sessions(&env, opts)
            .into_iter()
            .find(|s| s.session_id == conversation_id);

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
        let metadata = if m.models_used.is_empty() {
            None
        } else {
            Some(json!({ "modelsUsed": m.models_used }))
        };

        Ok(ExportedSession {
            harness: self.id(),
            conversation_id: m.session_id,
            title: m.title,
            workspace_paths: m.cwd.iter().cloned().collect(),
            project_path: m.cwd,
            code_commit_sha: None,
            code_branch: None,
            tags: vec!["opencode".to_string()],
            created_at: m.first_timestamp,
            updated_at: m.last_timestamp,
            turns,
            artifacts: Vec::new(),
            context_markdown: Some(context_md),
            metadata,
        })
    }

    async fn restore_head(
        &self,
        snapshot: &HydratedHeadSnapshot,
        opts: &RestoreOptions,
    ) -> AdapterResult<RestoreResult> {
        let env = opts.effective_env();
        if opts.mode == RestoreMode::Handoff || opts.dry_run {
            return create_handoff_restore(
                self.id(),
                self.display_name(),
                snapshot,
                opts,
                None::<fn(&Path, &Path) -> String>,
                Some("opencode"),
            );
        }

        let (data_dir, db_path, _, _) = self.resolve_dirs(&env);
        if env.is_tcc_protected(&data_dir) {
            return Err(AdapterError::TccProtectedPath {
                path: data_dir.display().to_string(),
            });
        }

        let handoff_bundle = materialize_handoff_bundle(&env, snapshot, opts.out_dir.as_deref())?;
        let target_cwd = opts
            .target_project_path
            .as_deref()
            .map(|p| resolve_path_lexical(&env, p))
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
            if snapshot.head.harness == HarnessId::Opencode {
                if let Some(cid) = candidate.filter(|c| is_safe_id(c)) {
                    cid.trim().to_string()
                } else {
                    format!("ses_{}", Uuid::new_v4().simple())
                }
            } else {
                format!("ses_{}", Uuid::new_v4().simple())
            }
        };

        let backup_path = write_opencode_native_sqlite(
            &data_dir,
            &db_path,
            &session_id,
            &target_cwd_str,
            snapshot,
            opts.force,
        )?;

        let launch_command = format!(
            "cd {} && opencode --session {session_id}",
            shell_quote_double(&target_cwd_str)
        );
        let instructions = format!(
            "Restored native OpenCode session ({} turn(s)) into {}\nResume natively with: {launch_command}",
            snapshot.turns.len(),
            db_path.display()
        );

        Ok(RestoreResult {
            harness: self.id(),
            mode: RestoreMode::Native,
            conversation_id: Some(session_id),
            native_path: Some(db_path),
            backup_path,
            handoff_path: Some(handoff_bundle.handoff_path),
            launch_command: Some(launch_command),
            instructions,
            warnings: Vec::new(),
        })
    }
}
