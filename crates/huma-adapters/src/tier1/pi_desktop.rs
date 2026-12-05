//! Tier 1 Adapter #9: `pi-desktop` (Pi Desktop).
//!
//! Features:
//! - Discovers `~/.pi-desktop`, `~/Library/Application Support/{pi-desktop,Pi Desktop}`,
//!   `~/.config/pi-desktop` (plus optional `PI_DESKTOP_DIR` / `PI_DESKTOP_HOME` env overrides)
//! - Strictly read-only WAL-safe `pi.sqlite` snapshot reading (`projects`, `sessions`, `turns`,
//!   `messages`) merged with dual-format `sessions/<sessionId>.jsonl` (Format A nested `message`
//!   envelope + Format B flat `schema: 1` host-core events)
//! - Automatic SQLite fallback when JSONL is absent or header-only (0 turns)
//! - Bidirectional native restore: atomic dual-format JSONL write + single-transaction `pi.sqlite`
//!   upsert (with `.huma-backups/` backup preserving unrelated tables, dynamic column probing,
//!   collision guard, and multi-head `target_conversation_id` coexistence) + `RestoreMode::Handoff`

use crate::error::{AdapterError, AdapterResult};
use crate::generic::handoff::{create_handoff_restore, materialize_handoff_bundle};
use crate::generic::sqlite_driver::{
    is_safe_sql_ident, list_sqlite_columns, list_sqlite_tables, sql_value_to_json,
    with_readonly_sqlite_or_default,
};
use crate::generic::utils::{
    atomic_write_file, backup_existing_file, derive_session_title, extract_text_from_json,
    filter_turns_since_step, is_generic_placeholder_title, is_redundant_prefix_title,
    is_valid_uuid, normalize_timestamp, now_iso, parse_timestamp_ms, paths_match_project,
    resolve_path_lexical, safe_stat_mtime_iso, safe_stat_mtime_ms, sanitize_safe_id,
    shell_quote_double, synthesize_markdown_context,
};
use crate::types::{
    AdapterEnv, ExportOptions, ExportedSession, ExportedTurn, HarnessAdapter, HarnessDetection,
    HydratedHeadSnapshot, ListFilter, LiveSessionSummary, RestoreMode, RestoreOptions,
    RestoreResult,
};
use huma_core::ids::HarnessId;
use huma_core::model::{TokenUsage, ToolCall, TurnRole, TurnStatus, TurnType};
use rusqlite::{params, Connection};
use serde_json::{json, Map, Value};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;
use uuid::Uuid;

#[derive(Debug, Clone, Default)]
pub struct PiDesktopAdapter {
    pub pi_desktop_dir_override: Option<PathBuf>,
}

impl PiDesktopAdapter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_dir(pi_desktop_dir: PathBuf) -> Self {
        Self {
            pi_desktop_dir_override: Some(pi_desktop_dir),
        }
    }

    /// Returns `(pi_desktop_dir, db_path, sessions_dir)`.
    pub fn resolve_dirs(&self, env: &AdapterEnv) -> (PathBuf, PathBuf, PathBuf) {
        let root = if let Some(ref custom) = self.pi_desktop_dir_override {
            custom.clone()
        } else if let Some(override_dir) = env
            .env_var("PI_DESKTOP_DIR")
            .or_else(|| env.env_var("PI_DESKTOP_HOME"))
        {
            resolve_path_lexical(env, override_dir)
        } else {
            resolve_default_pi_desktop_dir(env)
        };
        let db_path = root.join("pi.sqlite");
        let sessions_dir = root.join("sessions");
        (root, db_path, sessions_dir)
    }

    fn list_jsonl_files_map(&self, env: &AdapterEnv, sessions_dir: &Path) -> HashMap<String, PathBuf> {
        let mut map = HashMap::new();
        if env.is_tcc_protected(sessions_dir) || !sessions_dir.is_dir() {
            return map;
        }
        let Ok(entries) = fs::read_dir(sessions_dir) else {
            return map;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if !ft.is_file() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(stem) = name.strip_suffix(".jsonl") {
                if !stem.is_empty() {
                    map.insert(stem.to_string(), entry.path());
                }
            }
        }
        map
    }
}

fn resolve_default_pi_desktop_dir(env: &AdapterEnv) -> PathBuf {
    let candidates = [
        env.home_dir.join(".pi-desktop"),
        env.home_dir
            .join("Library")
            .join("Application Support")
            .join("pi-desktop"),
        env.home_dir
            .join("Library")
            .join("Application Support")
            .join("Pi Desktop"),
        env.home_dir.join(".config").join("pi-desktop"),
    ];
    for cand in &candidates {
        if !env.is_tcc_protected(cand) && cand.exists() {
            return cand.clone();
        }
    }
    candidates[0].clone()
}

// ---------------------------------------------------------------------------
// SQLite Snapshot Reader (`pi.sqlite`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct PiDesktopSessionRow {
    pub id: String,
    pub title: String,
    pub project_id: Option<i64>,
    pub project_path: Option<String>,
    pub model_id: Option<String>,
    pub created_at_iso: String,
    pub updated_at_iso: String,
}

#[derive(Debug, Clone)]
struct RawPiDesktopTurnRow {
    id: String,
    status: String,
    model_id: Option<String>,
    input_tokens: u64,
    output_tokens: u64,
}

#[derive(Debug, Clone)]
struct RawPiDesktopMessageRow {
    turn_id: Option<String>,
    role: String,
    tool_name: Option<String>,
    is_error: bool,
    text: String,
    created_at: Value,
}

#[derive(Debug, Clone, Default)]
struct PiDesktopDbSnapshot {
    sessions: Vec<PiDesktopSessionRow>,
    turns_by_session: HashMap<String, Vec<RawPiDesktopTurnRow>>,
    messages_by_session: HashMap<String, Vec<RawPiDesktopMessageRow>>,
}

fn col_or_null(cols: &HashSet<String>, name: &str) -> String {
    if is_safe_sql_ident(name) && cols.contains(name) {
        name.to_string()
    } else {
        format!("NULL AS {name}")
    }
}

fn read_pi_desktop_database(env: &AdapterEnv, db_path: &Path) -> PiDesktopDbSnapshot {
    if env.is_tcc_protected(db_path) || !db_path.is_file() {
        return PiDesktopDbSnapshot::default();
    }

    with_readonly_sqlite_or_default(db_path, PiDesktopDbSnapshot::default(), |conn| {
        let tables = list_sqlite_tables(conn);
        let mut project_path_by_id: HashMap<i64, String> = HashMap::new();

        if tables.contains("projects") {
            let p_cols = list_sqlite_columns(conn, "projects");
            if p_cols.contains("id") && p_cols.contains("path") {
                if let Ok(mut stmt) = conn.prepare("SELECT id, path FROM projects") {
                    if let Ok(mut rows) = stmt.query([]) {
                        while let Ok(Some(row)) = rows.next() {
                            if let (Ok(id), Ok(path)) =
                                (row.get::<_, i64>(0), row.get::<_, String>(1))
                            {
                                let trimmed = path.trim();
                                if !trimmed.is_empty() {
                                    project_path_by_id.insert(id, trimmed.to_string());
                                }
                            }
                        }
                    }
                }
            }
        }

        let mut sessions: Vec<PiDesktopSessionRow> = Vec::new();
        if tables.contains("sessions") {
            let s_cols = list_sqlite_columns(conn, "sessions");
            if s_cols.contains("id") {
                let order_clause = if s_cols.contains("updated_at") {
                    " ORDER BY updated_at DESC"
                } else {
                    ""
                };
                let sql = format!(
                    "SELECT id, {}, {}, {}, {}, {} FROM sessions{order_clause}",
                    col_or_null(&s_cols, "title"),
                    col_or_null(&s_cols, "project_id"),
                    col_or_null(&s_cols, "model_id"),
                    col_or_null(&s_cols, "created_at"),
                    col_or_null(&s_cols, "updated_at"),
                );
                if let Ok(mut stmt) = conn.prepare(&sql) {
                    if let Ok(mut rows) = stmt.query([]) {
                        while let Ok(Some(row)) = rows.next() {
                            let id = match row.get_ref(0).ok().map(sql_value_to_json) {
                                Some(Value::String(s)) if !s.trim().is_empty() => {
                                    s.trim().to_string()
                                }
                                Some(Value::Number(n)) => n.to_string(),
                                _ => continue,
                            };
                            let title = row
                                .get_ref(1)
                                .ok()
                                .map(sql_value_to_json)
                                .and_then(|v| v.as_str().map(ToString::to_string))
                                .unwrap_or_default();
                            let project_id = row
                                .get_ref(2)
                                .ok()
                                .map(sql_value_to_json)
                                .and_then(|v| v.as_i64());
                            let project_path = project_id
                                .and_then(|pid| project_path_by_id.get(&pid).cloned());
                            let model_id = row
                                .get_ref(3)
                                .ok()
                                .map(sql_value_to_json)
                                .and_then(|v| {
                                    v.as_str()
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .map(ToString::to_string)
                                });
                            let created_val =
                                row.get_ref(4).ok().map(sql_value_to_json).unwrap_or(Value::Null);
                            let updated_val =
                                row.get_ref(5).ok().map(sql_value_to_json).unwrap_or(Value::Null);
                            let fallback_now = now_iso();
                            let created_at_iso =
                                normalize_timestamp(&created_val).unwrap_or_else(|| fallback_now.clone());
                            let updated_at_iso =
                                normalize_timestamp(&updated_val).unwrap_or_else(|| created_at_iso.clone());

                            sessions.push(PiDesktopSessionRow {
                                id,
                                title,
                                project_id,
                                project_path,
                                model_id,
                                created_at_iso,
                                updated_at_iso,
                            });
                        }
                    }
                }
            }
        }

        let mut turns_by_session: HashMap<String, Vec<RawPiDesktopTurnRow>> = HashMap::new();
        if tables.contains("turns") {
            let t_cols = list_sqlite_columns(conn, "turns");
            if t_cols.contains("id") && t_cols.contains("session_id") {
                let order_clause = if t_cols.contains("started_at") {
                    " ORDER BY started_at ASC"
                } else {
                    " ORDER BY rowid ASC"
                };
                let sql = format!(
                    "SELECT id, session_id, {}, {}, {}, {} FROM turns{order_clause}",
                    col_or_null(&t_cols, "status"),
                    col_or_null(&t_cols, "model_id"),
                    col_or_null(&t_cols, "input_tokens"),
                    col_or_null(&t_cols, "output_tokens"),
                );
                if let Ok(mut stmt) = conn.prepare(&sql) {
                    if let Ok(mut rows) = stmt.query([]) {
                        while let Ok(Some(row)) = rows.next() {
                            let id = match row.get_ref(0).ok().map(sql_value_to_json) {
                                Some(Value::String(s)) => s,
                                Some(Value::Number(n)) => n.to_string(),
                                _ => continue,
                            };
                            let session_id = match row.get_ref(1).ok().map(sql_value_to_json) {
                                Some(Value::String(s)) => s,
                                Some(Value::Number(n)) => n.to_string(),
                                _ => continue,
                            };
                            let status = row
                                .get_ref(2)
                                .ok()
                                .map(sql_value_to_json)
                                .and_then(|v| v.as_str().map(ToString::to_string))
                                .unwrap_or_else(|| "completed".to_string());
                            let model_id = row
                                .get_ref(3)
                                .ok()
                                .map(sql_value_to_json)
                                .and_then(|v| {
                                    v.as_str()
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .map(ToString::to_string)
                                });
                            let input_tokens = row
                                .get_ref(4)
                                .ok()
                                .map(sql_value_to_json)
                                .and_then(|v| v.as_u64())
                                .unwrap_or(0);
                            let output_tokens = row
                                .get_ref(5)
                                .ok()
                                .map(sql_value_to_json)
                                .and_then(|v| v.as_u64())
                                .unwrap_or(0);

                            turns_by_session
                                .entry(session_id)
                                .or_default()
                                .push(RawPiDesktopTurnRow {
                                    id,
                                    status,
                                    model_id,
                                    input_tokens,
                                    output_tokens,
                                });
                        }
                    }
                }
            }
        }

        let mut messages_by_session: HashMap<String, Vec<RawPiDesktopMessageRow>> = HashMap::new();
        if tables.contains("messages") {
            let m_cols = list_sqlite_columns(conn, "messages");
            if m_cols.contains("session_id") && m_cols.contains("role") {
                let order_clause = if m_cols.contains("seq") && m_cols.contains("created_at") {
                    " ORDER BY seq ASC, created_at ASC"
                } else if m_cols.contains("seq") {
                    " ORDER BY seq ASC"
                } else {
                    " ORDER BY rowid ASC"
                };
                let sql = format!(
                    "SELECT session_id, {}, role, {}, {}, {}, {} FROM messages{order_clause}",
                    col_or_null(&m_cols, "turn_id"),
                    col_or_null(&m_cols, "tool_name"),
                    col_or_null(&m_cols, "is_error"),
                    col_or_null(&m_cols, "text"),
                    col_or_null(&m_cols, "created_at"),
                );
                if let Ok(mut stmt) = conn.prepare(&sql) {
                    if let Ok(mut rows) = stmt.query([]) {
                        while let Ok(Some(row)) = rows.next() {
                            let session_id = match row.get_ref(0).ok().map(sql_value_to_json) {
                                Some(Value::String(s)) => s,
                                Some(Value::Number(n)) => n.to_string(),
                                _ => continue,
                            };
                            let turn_id = row
                                .get_ref(1)
                                .ok()
                                .map(sql_value_to_json)
                                .and_then(|v| v.as_str().map(ToString::to_string));
                            let role = match row.get_ref(2).ok().map(sql_value_to_json) {
                                Some(Value::String(s)) => s,
                                _ => continue,
                            };
                            let tool_name = row
                                .get_ref(3)
                                .ok()
                                .map(sql_value_to_json)
                                .and_then(|v| {
                                    v.as_str()
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .map(ToString::to_string)
                                });
                            let is_error = row
                                .get_ref(4)
                                .ok()
                                .map(sql_value_to_json)
                                .and_then(|v| v.as_i64())
                                .unwrap_or(0)
                                != 0;
                            let text = row
                                .get_ref(5)
                                .ok()
                                .map(sql_value_to_json)
                                .and_then(|v| v.as_str().map(ToString::to_string))
                                .unwrap_or_default();
                            let created_at =
                                row.get_ref(6).ok().map(sql_value_to_json).unwrap_or(Value::Null);

                            messages_by_session
                                .entry(session_id)
                                .or_default()
                                .push(RawPiDesktopMessageRow {
                                    turn_id,
                                    role,
                                    tool_name,
                                    is_error,
                                    text,
                                    created_at,
                                });
                        }
                    }
                }
            }
        }

        Ok(PiDesktopDbSnapshot {
            sessions,
            turns_by_session,
            messages_by_session,
        })
    })
}

// ---------------------------------------------------------------------------
// Dual-Format JSONL Parser (`sessions/<sessionId>.jsonl`)
// ---------------------------------------------------------------------------

struct ParsedPiDesktopJsonl {
    cwd: Option<String>,
    explicit_title: Option<String>,
    turns: Vec<ExportedTurn>,
    models_used: Vec<String>,
    first_timestamp: Option<String>,
    last_timestamp: Option<String>,
}

fn parse_pi_desktop_usage(obj: &Map<String, Value>) -> Option<TokenUsage> {
    let get_u64 = |keys: &[&str]| -> Option<u64> {
        for k in keys {
            if let Some(v) = obj.get(*k) {
                if let Some(u) = v.as_u64() {
                    return Some(u);
                }
                if let Some(f) = v.as_f64() {
                    if f.is_finite() && f >= 0.0 {
                        return Some(f.floor() as u64);
                    }
                }
            }
        }
        None
    };
    let input_tokens = get_u64(&["inputTokens", "input"]);
    let output_tokens = get_u64(&["outputTokens", "output"]);
    let cache_read_tokens = get_u64(&["cacheReadTokens", "cacheRead"]);
    let total_tokens = get_u64(&["totalTokens"]).or_else(|| {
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

fn parse_pi_desktop_jsonl_file(
    file_path: &Path,
    opts: &ExportOptions,
) -> AdapterResult<ParsedPiDesktopJsonl> {
    let raw_text = fs::read_to_string(file_path)?;

    let mut cwd: Option<String> = None;
    let mut explicit_title: Option<String> = None;
    let mut first_timestamp: Option<String> = None;
    let mut last_timestamp: Option<String> = None;
    let mut models_set: BTreeSet<String> = BTreeSet::new();
    let mut turns: Vec<ExportedTurn> = Vec::new();
    let mut tool_call_index: HashMap<String, (usize, usize)> = HashMap::new();
    let mut seq: u64 = 0;

    for line in raw_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(Value::Object(entry)) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };

        let msg_obj = entry.get("message").and_then(Value::as_object);
        let ts = entry
            .get("timestamp")
            .and_then(normalize_timestamp)
            .or_else(|| entry.get("createdAt").and_then(normalize_timestamp))
            .or_else(|| {
                msg_obj
                    .and_then(|m| m.get("timestamp"))
                    .and_then(normalize_timestamp)
            });
        if let Some(ref t) = ts {
            if first_timestamp.is_none() {
                first_timestamp = Some(t.clone());
            }
            last_timestamp = Some(t.clone());
        }

        let entry_type = entry.get("type").and_then(Value::as_str).unwrap_or("");
        if entry_type == "session" {
            if let Some(c) = entry
                .get("cwd")
                .or_else(|| entry.get("projectPath"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                cwd = Some(c.to_string());
            }
            if let Some(t) = entry
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                explicit_title = Some(t.to_string());
            }
            continue;
        }

        if entry_type == "session_info" {
            if let Some(name) = entry
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                explicit_title = Some(name.to_string());
            }
            continue;
        }

        let native_turn_id = entry
            .get("id")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let native_parent_turn_id = entry
            .get("parentId")
            .and_then(Value::as_str)
            .map(ToString::to_string);

        // Format A: nested `message` envelope (Pi agent sidecar / dual-format JSONL)
        if entry_type == "message" {
            if let Some(msg) = msg_obj {
                let role_str = msg.get("role").and_then(Value::as_str).unwrap_or("");
                if role_str == "toolResult" {
                    let out_text = msg
                        .get("content")
                        .map(|c| extract_text_from_json(c).trim().to_string())
                        .unwrap_or_default();
                    let is_err = msg
                        .get("isError")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    if let Some(call_id) = msg.get("toolCallId").and_then(Value::as_str) {
                        if let Some(&(t_idx, tc_idx)) = tool_call_index.get(call_id) {
                            if let Some(turn) = turns.get_mut(t_idx) {
                                if let Some(tc) = turn.tool_calls.get_mut(tc_idx) {
                                    if is_err {
                                        tc.error = Some(if out_text.is_empty() {
                                            "Tool error".to_string()
                                        } else {
                                            out_text.clone()
                                        });
                                    } else if !out_text.is_empty() {
                                        tc.output = Some(Value::String(out_text.clone()));
                                    }
                                }
                            }
                        }
                    }
                    if opts.include_tool_results && !out_text.is_empty() {
                        seq += 1;
                        turns.push(ExportedTurn {
                            step_index: Some(seq),
                            role: TurnRole::Tool,
                            turn_type: TurnType::ToolResult,
                            content: out_text,
                            thinking: None,
                            tool_calls: Vec::new(),
                            model: None,
                            status: if is_err {
                                TurnStatus::Error
                            } else {
                                TurnStatus::Completed
                            },
                            usage: None,
                            code_provenance: None,
                            created_at: ts.unwrap_or_else(now_iso),
                            native_turn_id,
                            native_parent_turn_id,
                            metadata: None,
                        });
                    }
                    continue;
                }

                if role_str == "system" {
                    if opts.include_system_messages {
                        let sys_text = msg
                            .get("content")
                            .map(|c| extract_text_from_json(c).trim().to_string())
                            .unwrap_or_default();
                        if !sys_text.is_empty() {
                            seq += 1;
                            turns.push(ExportedTurn {
                                step_index: Some(seq),
                                role: TurnRole::System,
                                turn_type: TurnType::Message,
                                content: sys_text,
                                thinking: None,
                                tool_calls: Vec::new(),
                                model: None,
                                status: TurnStatus::Completed,
                                usage: None,
                                code_provenance: None,
                                created_at: ts.unwrap_or_else(now_iso),
                                native_turn_id,
                                native_parent_turn_id,
                                metadata: None,
                            });
                        }
                    }
                    continue;
                }

                let role = match role_str {
                    "user" => TurnRole::User,
                    "assistant" => TurnRole::Assistant,
                    _ => continue,
                };

                let mut text_parts: Vec<String> = Vec::new();
                let mut thinking_parts: Vec<String> = Vec::new();
                let mut tool_calls: Vec<ToolCall> = Vec::new();

                match msg.get("content") {
                    Some(Value::String(s)) if !s.trim().is_empty() => {
                        text_parts.push(s.trim().to_string());
                    }
                    Some(Value::Array(blocks)) => {
                        for block in blocks {
                            let Some(b) = block.as_object() else {
                                continue;
                            };
                            match b.get("type").and_then(Value::as_str).unwrap_or("") {
                                "text" => {
                                    if let Some(t) = b
                                        .get("text")
                                        .and_then(Value::as_str)
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                    {
                                        text_parts.push(t.to_string());
                                    }
                                }
                                "thinking" => {
                                    if let Some(t) = b
                                        .get("thinking")
                                        .and_then(Value::as_str)
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                    {
                                        thinking_parts.push(t.to_string());
                                    }
                                }
                                "toolCall" | "tool_use" => {
                                    if let Some(name) = b
                                        .get("name")
                                        .and_then(Value::as_str)
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                    {
                                        let id = b
                                            .get("id")
                                            .and_then(Value::as_str)
                                            .map(ToString::to_string);
                                        let arguments = b
                                            .get("arguments")
                                            .or_else(|| b.get("input"))
                                            .cloned();
                                        tool_calls.push(ToolCall {
                                            id,
                                            name: name.to_string(),
                                            arguments,
                                            output: None,
                                            error: None,
                                        });
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    _ => {}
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

                let model = if role == TurnRole::Assistant {
                    msg.get("model")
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

                let usage = if role == TurnRole::Assistant {
                    msg.get("usage")
                        .and_then(Value::as_object)
                        .and_then(parse_pi_desktop_usage)
                } else {
                    None
                };

                let stop_status = match msg.get("stopReason").and_then(Value::as_str) {
                    Some("error") => TurnStatus::Error,
                    Some("aborted") | Some("cancelled") | Some("canceled") => TurnStatus::Cancelled,
                    _ => TurnStatus::Completed,
                };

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
                let turn_idx = turns.len();
                for (tc_idx, tc) in tool_calls.iter().enumerate() {
                    if let Some(ref cid) = tc.id {
                        tool_call_index.insert(cid.clone(), (turn_idx, tc_idx));
                    }
                }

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
                    status: if role == TurnRole::Assistant {
                        stop_status
                    } else {
                        TurnStatus::Completed
                    },
                    usage,
                    code_provenance: None,
                    created_at: ts.unwrap_or_else(now_iso),
                    native_turn_id,
                    native_parent_turn_id,
                    metadata: None,
                });
                continue;
            }
        }

        // Format B: flat `schema: 1` host-core message/tool event records
        if matches!(entry_type, "message" | "tool_call" | "tool_result") {
            let role_str = entry.get("role").and_then(Value::as_str).unwrap_or("");
            if matches!(role_str, "tool" | "toolResult") || entry_type == "tool_result" {
                let out_text = entry
                    .get("text")
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_string())
                    .or_else(|| {
                        entry
                            .get("content")
                            .map(|c| extract_text_from_json(c).trim().to_string())
                    })
                    .unwrap_or_default();
                let is_err = entry
                    .get("isError")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if let Some(call_id) = entry.get("toolCallId").and_then(Value::as_str) {
                    if let Some(&(t_idx, tc_idx)) = tool_call_index.get(call_id) {
                        if let Some(turn) = turns.get_mut(t_idx) {
                            if let Some(tc) = turn.tool_calls.get_mut(tc_idx) {
                                if is_err {
                                    tc.error = Some(if out_text.is_empty() {
                                        "Tool error".to_string()
                                    } else {
                                        out_text.clone()
                                    });
                                } else if !out_text.is_empty() {
                                    tc.output = Some(Value::String(out_text.clone()));
                                }
                            }
                        }
                    }
                }
                if opts.include_tool_results && !out_text.is_empty() {
                    seq += 1;
                    turns.push(ExportedTurn {
                        step_index: Some(seq),
                        role: TurnRole::Tool,
                        turn_type: TurnType::ToolResult,
                        content: out_text,
                        thinking: None,
                        tool_calls: Vec::new(),
                        model: None,
                        status: if is_err {
                            TurnStatus::Error
                        } else {
                            TurnStatus::Completed
                        },
                        usage: None,
                        code_provenance: None,
                        created_at: ts.unwrap_or_else(now_iso),
                        native_turn_id,
                        native_parent_turn_id,
                        metadata: None,
                    });
                }
                continue;
            }

            let role = match role_str {
                "user" => TurnRole::User,
                "assistant" => TurnRole::Assistant,
                _ => continue,
            };

            let content = entry
                .get("text")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_string())
                .or_else(|| {
                    entry
                        .get("content")
                        .map(|c| extract_text_from_json(c).trim().to_string())
                })
                .unwrap_or_default();
            let thinking = entry
                .get("thinking")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);

            let mut tool_calls: Vec<ToolCall> = Vec::new();
            if let Some(arr) = entry.get("toolCalls").and_then(Value::as_array) {
                for item in arr {
                    let Some(tc_obj) = item.as_object() else {
                        continue;
                    };
                    if let Some(name) = tc_obj
                        .get("name")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        tool_calls.push(ToolCall {
                            id: tc_obj
                                .get("id")
                                .and_then(Value::as_str)
                                .map(ToString::to_string),
                            name: name.to_string(),
                            arguments: tc_obj.get("arguments").cloned(),
                            output: tc_obj.get("output").filter(|v| !v.is_null()).cloned(),
                            error: tc_obj
                                .get("error")
                                .and_then(Value::as_str)
                                .map(ToString::to_string),
                        });
                    }
                }
            } else if let Some(name) = entry
                .get("toolName")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                tool_calls.push(ToolCall {
                    id: entry
                        .get("toolCallId")
                        .and_then(Value::as_str)
                        .map(ToString::to_string),
                    name: name.to_string(),
                    arguments: None,
                    output: None,
                    error: None,
                });
            }

            if content.is_empty() && thinking.is_none() && tool_calls.is_empty() {
                continue;
            }

            let model = if role == TurnRole::Assistant {
                entry
                    .get("model")
                    .or_else(|| entry.get("modelId"))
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

            let usage = if role == TurnRole::Assistant {
                entry
                    .get("usage")
                    .and_then(Value::as_object)
                    .and_then(parse_pi_desktop_usage)
            } else {
                None
            };

            let is_err = entry
                .get("isError")
                .and_then(Value::as_bool)
                .unwrap_or(false);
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
            let turn_idx = turns.len();
            for (tc_idx, tc) in tool_calls.iter().enumerate() {
                if let Some(ref cid) = tc.id {
                    tool_call_index.insert(cid.clone(), (turn_idx, tc_idx));
                }
            }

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
                status: if is_err {
                    TurnStatus::Error
                } else {
                    TurnStatus::Completed
                },
                usage,
                code_provenance: None,
                created_at: ts.unwrap_or_else(now_iso),
                native_turn_id,
                native_parent_turn_id,
                metadata: None,
            });
        }
    }

    Ok(ParsedPiDesktopJsonl {
        cwd,
        explicit_title,
        turns,
        models_used: models_set.into_iter().collect(),
        first_timestamp,
        last_timestamp,
    })
}

fn reconstruct_turns_from_sqlite(
    messages: &[RawPiDesktopMessageRow],
    db_turns: &[RawPiDesktopTurnRow],
    session_model_id: Option<&str>,
    opts: &ExportOptions,
) -> (Vec<ExportedTurn>, Vec<String>) {
    let turn_map: HashMap<&str, &RawPiDesktopTurnRow> =
        db_turns.iter().map(|t| (t.id.as_str(), t)).collect();

    let mut turns: Vec<ExportedTurn> = Vec::new();
    let mut models_set: BTreeSet<String> = BTreeSet::new();
    let mut seq: u64 = 0;

    for m in messages {
        let created_at = normalize_timestamp(&m.created_at).unwrap_or_else(now_iso);
        let text = m.text.trim().to_string();
        let linked_turn = m
            .turn_id
            .as_deref()
            .and_then(|tid| turn_map.get(tid).copied());

        if m.role == "tool" || m.role == "toolResult" {
            if opts.include_tool_results && !text.is_empty() {
                seq += 1;
                turns.push(ExportedTurn {
                    step_index: Some(seq),
                    role: TurnRole::Tool,
                    turn_type: TurnType::ToolResult,
                    content: text,
                    thinking: None,
                    tool_calls: Vec::new(),
                    model: None,
                    status: if m.is_error {
                        TurnStatus::Error
                    } else {
                        TurnStatus::Completed
                    },
                    usage: None,
                    code_provenance: None,
                    created_at,
                    native_turn_id: None,
                    native_parent_turn_id: None,
                    metadata: None,
                });
            }
            continue;
        }

        if m.role == "system" {
            if opts.include_system_messages && !text.is_empty() {
                seq += 1;
                turns.push(ExportedTurn {
                    step_index: Some(seq),
                    role: TurnRole::System,
                    turn_type: TurnType::Message,
                    content: text,
                    thinking: None,
                    tool_calls: Vec::new(),
                    model: None,
                    status: TurnStatus::Completed,
                    usage: None,
                    code_provenance: None,
                    created_at,
                    native_turn_id: None,
                    native_parent_turn_id: None,
                    metadata: None,
                });
            }
            continue;
        }

        let role = match m.role.as_str() {
            "user" => TurnRole::User,
            "assistant" => TurnRole::Assistant,
            _ => continue,
        };

        let tool_calls: Vec<ToolCall> = match m.tool_name.as_deref() {
            Some(tn) if !tn.trim().is_empty() => vec![ToolCall {
                id: None,
                name: tn.trim().to_string(),
                arguments: None,
                output: None,
                error: None,
            }],
            _ => Vec::new(),
        };
        if text.is_empty() && tool_calls.is_empty() {
            continue;
        }

        let model = if role == TurnRole::Assistant {
            linked_turn
                .and_then(|t| t.model_id.clone())
                .or_else(|| session_model_id.map(ToString::to_string))
        } else {
            None
        };
        if let Some(ref model_name) = model {
            models_set.insert(model_name.clone());
        }

        let usage = if role == TurnRole::Assistant {
            linked_turn.and_then(|t| {
                if t.input_tokens > 0 || t.output_tokens > 0 {
                    Some(TokenUsage {
                        input_tokens: Some(t.input_tokens),
                        output_tokens: Some(t.output_tokens),
                        cache_read_tokens: None,
                        total_tokens: Some(t.input_tokens + t.output_tokens),
                    })
                } else {
                    None
                }
            })
        } else {
            None
        };

        let is_tool_only = text.is_empty() && !tool_calls.is_empty();
        let final_content = if !text.is_empty() {
            text
        } else {
            let names: Vec<&str> = tool_calls.iter().map(|tc| tc.name.as_str()).collect();
            format!("[Tool calls: {}]", names.join(", "))
        };
        let status = if m.is_error || linked_turn.map(|t| t.status.as_str()) == Some("failed") {
            TurnStatus::Error
        } else {
            TurnStatus::Completed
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
            thinking: None,
            tool_calls,
            model,
            status,
            usage,
            code_provenance: None,
            created_at,
            native_turn_id: None,
            native_parent_turn_id: None,
            metadata: None,
        });
    }

    (turns, models_set.into_iter().collect())
}

// ---------------------------------------------------------------------------
// Bidirectional Native Restore (`sessions/<id>.jsonl` + `pi.sqlite` upsert)
// ---------------------------------------------------------------------------

fn is_synthetic_tool_placeholder(content: &str, tool_calls: &[ToolCall]) -> bool {
    if tool_calls.is_empty() {
        return false;
    }
    let trimmed = content.trim();
    (trimmed.starts_with("[Tool call") && trimmed.ends_with(']')) || trimmed == "[Thinking]"
}

struct PendingTurnRow {
    id: String,
    status: String,
    model_id: Option<String>,
    input_tokens: i64,
    output_tokens: i64,
    started_at: i64,
    ended_at: i64,
}

struct PendingMessageRow {
    id: String,
    turn_id: Option<String>,
    seq: i64,
    role: String,
    tool_name: Option<String>,
    is_error: i64,
    text: String,
    created_at: i64,
}

fn write_pi_desktop_native_session(
    pi_desktop_dir: &Path,
    db_path: &Path,
    sessions_dir: &Path,
    session_id: &str,
    target_cwd: &str,
    snapshot: &HydratedHeadSnapshot,
) -> AdapterResult<(PathBuf, Option<PathBuf>)> {
    let jsonl_path = sessions_dir.join(format!("{session_id}.jsonl"));
    let backup_path = backup_existing_file(pi_desktop_dir, db_path, "pi", ".sqlite")?;

    let created_at_iso = if snapshot.session.created_at.trim().is_empty() {
        now_iso()
    } else {
        snapshot.session.created_at.clone()
    };
    let updated_at_iso = if snapshot.snapshot.created_at.trim().is_empty() {
        created_at_iso.clone()
    } else {
        snapshot.snapshot.created_at.clone()
    };
    let created_at_ms = parse_timestamp_ms(&created_at_iso)
        .unwrap_or_else(|| chrono::Utc::now().timestamp_millis());
    let updated_at_ms = parse_timestamp_ms(&updated_at_iso).unwrap_or(created_at_ms);

    let mut jsonl_lines: Vec<String> = vec![serde_json::to_string(&json!({
        "type": "session",
        "createdAt": created_at_iso,
        "schema": 1,
        "sessionId": session_id,
        "cwd": target_cwd,
    }))?];

    let mut db_turns: Vec<PendingTurnRow> = Vec::new();
    let mut db_messages: Vec<PendingMessageRow> = Vec::new();
    let mut prev_entry_id: Option<String> = None;
    let mut seq_counter: i64 = 0;
    let mut active_turn_id: Option<String> = None;
    let mut last_model_id: Option<String> = None;
    let mut has_thinking = false;

    for turn in &snapshot.turns {
        if !matches!(turn.role, TurnRole::User | TurnRole::Assistant) {
            continue;
        }
        let ts_ms = parse_timestamp_ms(&turn.created_at).unwrap_or(created_at_ms);
        let msg_id = Uuid::new_v4().to_string();

        if turn.role == TurnRole::User {
            let turn_id = Uuid::new_v4().to_string();
            active_turn_id = Some(turn_id.clone());
            seq_counter += 1;

            jsonl_lines.push(serde_json::to_string(&json!({
                "type": "message",
                "id": msg_id,
                "parentId": prev_entry_id,
                "sessionId": session_id,
                "turnId": turn_id,
                "seq": seq_counter,
                "timestamp": turn.created_at,
                "role": "user",
                "text": turn.content,
                "message": {
                    "role": "user",
                    "content": [{ "type": "text", "text": turn.content }],
                    "timestamp": ts_ms,
                }
            }))?);
            prev_entry_id = Some(msg_id.clone());

            db_turns.push(PendingTurnRow {
                id: turn_id.clone(),
                status: "completed".to_string(),
                model_id: None,
                input_tokens: 0,
                output_tokens: 0,
                started_at: ts_ms,
                ended_at: ts_ms,
            });
            db_messages.push(PendingMessageRow {
                id: msg_id,
                turn_id: Some(turn_id),
                seq: seq_counter,
                role: "user".to_string(),
                tool_name: None,
                is_error: 0,
                text: turn.content.clone(),
                created_at: ts_ms,
            });
            continue;
        }

        // Assistant turn
        let turn_row_id = if let Some(ref existing_tid) = active_turn_id {
            if let Some(last_tr) = db_turns.last_mut() {
                if let Some(ref m) = turn.model {
                    last_tr.model_id = Some(m.clone());
                }
                last_tr.input_tokens += turn
                    .usage
                    .as_ref()
                    .and_then(|u| u.input_tokens)
                    .unwrap_or(0) as i64;
                last_tr.output_tokens += turn
                    .usage
                    .as_ref()
                    .and_then(|u| u.output_tokens)
                    .unwrap_or(0) as i64;
                last_tr.ended_at = ts_ms;
                if turn.status == TurnStatus::Error {
                    last_tr.status = "failed".to_string();
                }
            }
            existing_tid.clone()
        } else {
            let new_tid = Uuid::new_v4().to_string();
            db_turns.push(PendingTurnRow {
                id: new_tid.clone(),
                status: if turn.status == TurnStatus::Error {
                    "failed".to_string()
                } else {
                    "completed".to_string()
                },
                model_id: turn.model.clone(),
                input_tokens: turn
                    .usage
                    .as_ref()
                    .and_then(|u| u.input_tokens)
                    .unwrap_or(0) as i64,
                output_tokens: turn
                    .usage
                    .as_ref()
                    .and_then(|u| u.output_tokens)
                    .unwrap_or(0) as i64,
                started_at: ts_ms,
                ended_at: ts_ms,
            });
            new_tid
        };

        if let Some(ref m) = turn.model {
            last_model_id = Some(m.clone());
        }

        let mut blocks: Vec<Value> = Vec::new();
        if let Some(ref th) = turn.thinking {
            if !th.trim().is_empty() {
                has_thinking = true;
                blocks.push(json!({ "type": "thinking", "thinking": th }));
            }
        }
        let clean_text = if is_synthetic_tool_placeholder(&turn.content, &turn.tool_calls) {
            ""
        } else {
            turn.content.trim()
        };
        if !clean_text.is_empty() {
            blocks.push(json!({ "type": "text", "text": clean_text }));
        }

        let mut emitted_calls: Vec<(String, &ToolCall)> = Vec::new();
        for tc in &turn.tool_calls {
            let call_id = tc
                .id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| format!("call_{}", &Uuid::new_v4().simple().to_string()[..8]));
            blocks.push(json!({
                "type": "toolCall",
                "id": call_id,
                "name": tc.name,
                "arguments": tc.arguments.clone().unwrap_or_else(|| json!({})),
            }));
            emitted_calls.push((call_id, tc));
        }

        if blocks.is_empty() {
            blocks.push(json!({ "type": "text", "text": turn.content }));
        }

        seq_counter += 1;
        let text_for_flat = if clean_text.is_empty() {
            turn.content.as_str()
        } else {
            clean_text
        };

        let mut nested_msg = Map::new();
        nested_msg.insert("role".to_string(), Value::String("assistant".to_string()));
        nested_msg.insert("content".to_string(), Value::Array(blocks));
        if let Some(ref m) = turn.model {
            nested_msg.insert("model".to_string(), Value::String(m.clone()));
        }
        if let Some(ref u) = turn.usage {
            let input = u.input_tokens.unwrap_or(0);
            let output = u.output_tokens.unwrap_or(0);
            let cache_read = u.cache_read_tokens.unwrap_or(0);
            let total = u.total_tokens.unwrap_or(input + output);
            nested_msg.insert(
                "usage".to_string(),
                json!({
                    "input": input,
                    "output": output,
                    "cacheRead": cache_read,
                    "totalTokens": total,
                }),
            );
        }
        nested_msg.insert(
            "stopReason".to_string(),
            Value::String(if turn.status == TurnStatus::Error {
                "error".to_string()
            } else {
                "stop".to_string()
            }),
        );
        nested_msg.insert("timestamp".to_string(), json!(ts_ms));

        let mut outer_rec = Map::new();
        outer_rec.insert("type".to_string(), Value::String("message".to_string()));
        outer_rec.insert("id".to_string(), Value::String(msg_id.clone()));
        outer_rec.insert(
            "parentId".to_string(),
            prev_entry_id
                .as_ref()
                .map(|s| Value::String(s.clone()))
                .unwrap_or(Value::Null),
        );
        outer_rec.insert("sessionId".to_string(), Value::String(session_id.to_string()));
        outer_rec.insert("turnId".to_string(), Value::String(turn_row_id.clone()));
        outer_rec.insert("seq".to_string(), json!(seq_counter));
        outer_rec.insert("timestamp".to_string(), Value::String(turn.created_at.clone()));
        outer_rec.insert("role".to_string(), Value::String("assistant".to_string()));
        outer_rec.insert("text".to_string(), Value::String(text_for_flat.to_string()));
        if let Some(ref m) = turn.model {
            outer_rec.insert("modelId".to_string(), Value::String(m.clone()));
        }
        outer_rec.insert("message".to_string(), Value::Object(nested_msg));

        jsonl_lines.push(serde_json::to_string(&Value::Object(outer_rec))?);
        prev_entry_id = Some(msg_id.clone());

        db_messages.push(PendingMessageRow {
            id: msg_id,
            turn_id: Some(turn_row_id.clone()),
            seq: seq_counter,
            role: "assistant".to_string(),
            tool_name: emitted_calls.first().map(|(_, tc)| tc.name.clone()),
            is_error: i64::from(turn.status == TurnStatus::Error),
            text: text_for_flat.to_string(),
            created_at: ts_ms,
        });

        for (call_id, tc) in emitted_calls {
            if tc.output.is_none() && tc.error.is_none() {
                continue;
            }
            let res_id = Uuid::new_v4().to_string();
            seq_counter += 1;
            let res_text = if let Some(ref err) = tc.error {
                err.clone()
            } else if let Some(ref out) = tc.output {
                match out {
                    Value::String(s) => s.clone(),
                    other => serde_json::to_string(other).unwrap_or_default(),
                }
            } else {
                String::new()
            };

            jsonl_lines.push(serde_json::to_string(&json!({
                "type": "message",
                "id": res_id,
                "parentId": prev_entry_id,
                "sessionId": session_id,
                "turnId": turn_row_id,
                "seq": seq_counter,
                "timestamp": turn.created_at,
                "role": "toolResult",
                "text": res_text,
                "message": {
                    "role": "toolResult",
                    "toolCallId": call_id,
                    "toolName": tc.name,
                    "content": [{ "type": "text", "text": res_text }],
                    "isError": tc.error.is_some(),
                    "timestamp": ts_ms,
                }
            }))?);
            prev_entry_id = Some(res_id.clone());

            db_messages.push(PendingMessageRow {
                id: res_id,
                turn_id: Some(turn_row_id.clone()),
                seq: seq_counter,
                role: "tool".to_string(),
                tool_name: Some(tc.name.clone()),
                is_error: i64::from(tc.error.is_some()),
                text: res_text,
                created_at: ts_ms,
            });
        }
    }

    // 1. Atomic write `sessions/<sessionId>.jsonl`
    let mut jsonl_payload = jsonl_lines.join("\n");
    jsonl_payload.push('\n');
    atomic_write_file(&jsonl_path, jsonl_payload.as_bytes())?;

    // 2. Single-transaction upsert into `pi.sqlite`
    if let Some(parent) = db_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut conn = Connection::open(db_path)?;
    let _ = conn.busy_timeout(Duration::from_millis(3000));
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS projects (
            id             INTEGER PRIMARY KEY,
            path           TEXT NOT NULL UNIQUE,
            name           TEXT NOT NULL,
            pinned         INTEGER NOT NULL DEFAULT 0,
            created_at     INTEGER NOT NULL,
            last_opened_at INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS sessions (
            id              TEXT PRIMARY KEY,
            title           TEXT NOT NULL DEFAULT '',
            project_id      INTEGER REFERENCES projects(id) ON DELETE SET NULL,
            provider_id     TEXT,
            model_id        TEXT,
            mode            TEXT NOT NULL DEFAULT 'agent',
            thinking_level  TEXT NOT NULL DEFAULT 'off',
            permission_mode TEXT NOT NULL DEFAULT 'inherit',
            source          TEXT,
            pinned          INTEGER NOT NULL DEFAULT 0,
            last_seq        INTEGER NOT NULL DEFAULT 0,
            created_at      INTEGER NOT NULL,
            updated_at      INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS turns (
            id            TEXT PRIMARY KEY,
            session_id    TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
            status        TEXT NOT NULL DEFAULT 'running',
            provider_id   TEXT,
            model_id      TEXT,
            error_code    TEXT,
            input_tokens  INTEGER NOT NULL DEFAULT 0,
            output_tokens INTEGER NOT NULL DEFAULT 0,
            usage_json    TEXT,
            started_at    INTEGER NOT NULL,
            ended_at      INTEGER
        );
        CREATE TABLE IF NOT EXISTS messages (
            mid          INTEGER PRIMARY KEY,
            id           TEXT NOT NULL UNIQUE,
            session_id   TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
            turn_id      TEXT REFERENCES turns(id) ON DELETE SET NULL,
            seq          INTEGER NOT NULL,
            role         TEXT NOT NULL,
            tool_name    TEXT,
            is_error     INTEGER NOT NULL DEFAULT 0,
            text         TEXT,
            created_at   INTEGER NOT NULL,
            UNIQUE (session_id, seq)
        );",
    )?;

    let session_cols = list_sqlite_columns(&conn, "sessions");
    let tx = conn.transaction()?;

    let proj_name = Path::new(target_cwd)
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| target_cwd.to_string());

    tx.execute(
        "INSERT INTO projects (path, name, pinned, created_at, last_opened_at)
         VALUES (?1, ?2, 0, ?3, ?4)
         ON CONFLICT(path) DO UPDATE SET last_opened_at = excluded.last_opened_at",
        params![target_cwd, proj_name, created_at_ms, updated_at_ms],
    )?;

    let project_id: Option<i64> = tx
        .query_row(
            "SELECT id FROM projects WHERE path = ?1",
            [target_cwd],
            |r| r.get(0),
        )
        .ok();

    let first_user_text = snapshot
        .turns
        .iter()
        .find(|t| t.role == TurnRole::User && !t.content.trim().is_empty())
        .map(|t| t.content.as_str());
    let trimmed_title = snapshot.session.title.trim();
    let explicit_session_title = if trimmed_title.is_empty()
        || is_generic_placeholder_title(trimmed_title)
        || first_user_text.is_some_and(|u| is_redundant_prefix_title(trimmed_title, u))
    {
        String::new()
    } else {
        trimmed_title.to_string()
    };

    let candidates: [(&str, rusqlite::types::Value); 12] = [
        ("id", rusqlite::types::Value::Text(session_id.to_string())),
        (
            "title",
            rusqlite::types::Value::Text(explicit_session_title),
        ),
        (
            "project_id",
            project_id
                .map(rusqlite::types::Value::Integer)
                .unwrap_or(rusqlite::types::Value::Null),
        ),
        (
            "model_id",
            last_model_id
                .map(rusqlite::types::Value::Text)
                .unwrap_or(rusqlite::types::Value::Null),
        ),
        ("mode", rusqlite::types::Value::Text("agent".to_string())),
        (
            "thinking_level",
            rusqlite::types::Value::Text(if has_thinking { "high" } else { "off" }.to_string()),
        ),
        (
            "permission_mode",
            rusqlite::types::Value::Text("inherit".to_string()),
        ),
        ("source", rusqlite::types::Value::Text("huma".to_string())),
        ("pinned", rusqlite::types::Value::Integer(0)),
        ("last_seq", rusqlite::types::Value::Integer(seq_counter)),
        ("created_at", rusqlite::types::Value::Integer(created_at_ms)),
        ("updated_at", rusqlite::types::Value::Integer(updated_at_ms)),
    ];

    let mut cols: Vec<&str> = Vec::new();
    let mut vals: Vec<rusqlite::types::Value> = Vec::new();
    for (col_name, val) in candidates {
        if session_cols.contains(col_name) {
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
    let upsert_sql = format!(
        "INSERT INTO sessions ({}) VALUES ({}) ON CONFLICT(id) DO UPDATE SET {}",
        cols.join(", "),
        placeholders.join(", "),
        updates.join(", ")
    );
    tx.execute(&upsert_sql, rusqlite::params_from_iter(vals))?;

    tx.execute("DELETE FROM messages WHERE session_id = ?1", [session_id])?;
    tx.execute("DELETE FROM turns WHERE session_id = ?1", [session_id])?;

    {
        let mut insert_turn = tx.prepare(
            "INSERT INTO turns (id, session_id, status, model_id, input_tokens, output_tokens, started_at, ended_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )?;
        for tr in &db_turns {
            insert_turn.execute(params![
                tr.id,
                session_id,
                tr.status,
                tr.model_id,
                tr.input_tokens,
                tr.output_tokens,
                tr.started_at,
                tr.ended_at,
            ])?;
        }
    }

    {
        let mut insert_msg = tx.prepare(
            "INSERT INTO messages (id, session_id, turn_id, seq, role, tool_name, is_error, text, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        )?;
        for mr in &db_messages {
            insert_msg.execute(params![
                mr.id,
                session_id,
                mr.turn_id,
                mr.seq,
                mr.role,
                mr.tool_name,
                mr.is_error,
                mr.text,
                mr.created_at,
            ])?;
        }
    }

    tx.commit()?;
    Ok((jsonl_path, backup_path))
}

#[async_trait::async_trait]
impl HarnessAdapter for PiDesktopAdapter {
    fn id(&self) -> HarnessId {
        HarnessId::PiDesktop
    }

    fn display_name(&self) -> &'static str {
        "Pi Desktop"
    }

    async fn detect(&self, env: &AdapterEnv) -> AdapterResult<HarnessDetection> {
        let (root, db_path, sessions_dir) = self.resolve_dirs(env);
        if !env.is_tcc_protected(&db_path) && db_path.is_file() {
            return Ok(HarnessDetection {
                harness: self.id(),
                display_name: self.display_name().to_string(),
                detected: true,
                data_dir: Some(root),
                details: None,
            });
        }
        if !env.is_tcc_protected(&sessions_dir) && sessions_dir.is_dir() {
            return Ok(HarnessDetection {
                harness: self.id(),
                display_name: self.display_name().to_string(),
                detected: true,
                data_dir: Some(sessions_dir),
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
        let (_, db_path, sessions_dir) = self.resolve_dirs(&env);
        let default_opts = ExportOptions {
            env: Some(env.clone()),
            include_tool_results: false,
            include_system_messages: false,
            include_native_mirror: false,
            include_full_transcript: false,
            since_step_index: None,
        };

        let db_snap = read_pi_desktop_database(&env, &db_path);
        let db_session_map: HashMap<&str, &PiDesktopSessionRow> = db_snap
            .sessions
            .iter()
            .map(|r| (r.id.as_str(), r))
            .collect();
        let jsonl_map = self.list_jsonl_files_map(&env, &sessions_dir);

        let mut all_ids: BTreeSet<String> = BTreeSet::new();
        for s in &db_snap.sessions {
            all_ids.insert(s.id.clone());
        }
        for id in jsonl_map.keys() {
            all_ids.insert(id.clone());
        }

        let db_mtime_ms = if !env.is_tcc_protected(&db_path) && db_path.is_file() {
            safe_stat_mtime_ms(&db_path)
        } else {
            None
        };

        let mut summaries = Vec::new();
        for session_id in all_ids {
            let db_row = db_session_map.get(session_id.as_str()).copied();
            let jsonl_path = jsonl_map.get(&session_id);

            let mut turns_count: usize = 0;
            let mut first_user_text: Option<String> = None;
            let mut jsonl_cwd: Option<String> = None;
            let mut jsonl_title: Option<String> = None;
            let mut jsonl_updated_iso: Option<String> = None;

            if let Some(jp) = jsonl_path {
                if let Ok(parsed) = parse_pi_desktop_jsonl_file(jp, &default_opts) {
                    turns_count = parsed.turns.len();
                    first_user_text = parsed
                        .turns
                        .iter()
                        .find(|t| t.role == TurnRole::User)
                        .map(|t| t.content.clone());
                    jsonl_cwd = parsed.cwd;
                    jsonl_title = parsed.explicit_title;
                    jsonl_updated_iso = parsed.last_timestamp.or_else(|| Some(safe_stat_mtime_iso(jp)));
                }
            }

            if turns_count == 0 {
                let db_messages = db_snap
                    .messages_by_session
                    .get(&session_id)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let db_turns = db_snap
                    .turns_by_session
                    .get(&session_id)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let (reconstructed, _) = reconstruct_turns_from_sqlite(
                    db_messages,
                    db_turns,
                    db_row.and_then(|r| r.model_id.as_deref()),
                    &default_opts,
                );
                turns_count = reconstructed.len();
                if first_user_text.is_none() {
                    first_user_text = reconstructed
                        .iter()
                        .find(|t| t.role == TurnRole::User)
                        .map(|t| t.content.clone());
                }
            }

            if turns_count == 0 {
                continue;
            }

            let project_path = db_row
                .and_then(|r| r.project_path.clone())
                .or(jsonl_cwd);
            if let Some(ref target_proj) = filter.project_path {
                let Some(ref cand) = project_path else {
                    continue;
                };
                if !paths_match_project(&env, cand, target_proj) {
                    continue;
                }
            }

            let db_title = db_row
                .map(|r| r.title.trim())
                .filter(|s| !s.is_empty());
            let title = derive_session_title(
                &[db_title, jsonl_title.as_deref(), first_user_text.as_deref()],
                "Pi Desktop",
                &session_id,
            );
            let updated_at = db_row
                .map(|r| r.updated_at_iso.clone())
                .or(jsonl_updated_iso)
                .unwrap_or_else(now_iso);
            let updated_mtime_ms = parse_timestamp_ms(&updated_at)
                .or_else(|| jsonl_path.and_then(|p| safe_stat_mtime_ms(p)))
                .or(db_mtime_ms);
            if let (Some(cutoff), Some(actual)) = (filter.modified_after_ms, updated_mtime_ms) {
                if actual < cutoff {
                    continue;
                }
            }

            summaries.push(LiveSessionSummary {
                harness: self.id(),
                conversation_id: session_id,
                title,
                workspace_paths: project_path.iter().cloned().collect(),
                project_path,
                updated_at,
                updated_mtime_ms,
                step_count: Some(turns_count as u64),
                status: None,
                harness_project_id: db_row.and_then(|r| r.project_id).map(|id| id.to_string()),
                parent_conversation_id: None,
                has_transcript: true,
                has_native_store: db_row.is_some(),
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
        let (_, db_path, sessions_dir) = self.resolve_dirs(&env);

        let db_snap = read_pi_desktop_database(&env, &db_path);
        let db_row = db_snap.sessions.iter().find(|s| s.id == conversation_id);
        let jsonl_map = self.list_jsonl_files_map(&env, &sessions_dir);
        let jsonl_path = jsonl_map.get(conversation_id);

        if db_row.is_none() && jsonl_path.is_none() {
            return Err(AdapterError::ConversationNotFound {
                harness: self.id(),
                conversation_id: conversation_id.to_string(),
            });
        }

        let mut turns: Vec<ExportedTurn> = Vec::new();
        let mut models_set: BTreeSet<String> = BTreeSet::new();
        let mut jsonl_cwd: Option<String> = None;
        let mut jsonl_title: Option<String> = None;
        let mut first_timestamp: Option<String> = None;
        let mut last_timestamp: Option<String> = None;

        if let Some(jp) = jsonl_path {
            if let Ok(parsed) = parse_pi_desktop_jsonl_file(jp, opts) {
                turns = parsed.turns;
                for m in parsed.models_used {
                    models_set.insert(m);
                }
                jsonl_cwd = parsed.cwd;
                jsonl_title = parsed.explicit_title;
                first_timestamp = parsed.first_timestamp;
                last_timestamp = parsed.last_timestamp;
            }
        }

        if turns.is_empty() {
            let db_messages = db_snap
                .messages_by_session
                .get(conversation_id)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let db_turns = db_snap
                .turns_by_session
                .get(conversation_id)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let (reconstructed, recon_models) = reconstruct_turns_from_sqlite(
                db_messages,
                db_turns,
                db_row.and_then(|r| r.model_id.as_deref()),
                opts,
            );
            turns = reconstructed;
            for m in recon_models {
                models_set.insert(m);
            }
        }

        if let Some(ref db_model) = db_row.and_then(|r| r.model_id.clone()) {
            models_set.insert(db_model.clone());
            for t in &mut turns {
                if t.role == TurnRole::Assistant && t.model.is_none() {
                    t.model = Some(db_model.clone());
                }
            }
        }

        let project_path = db_row
            .and_then(|r| r.project_path.clone())
            .or(jsonl_cwd);
        let first_user_text = turns
            .iter()
            .find(|t| t.role == TurnRole::User)
            .map(|t| t.content.clone());
        let db_title = db_row
            .map(|r| r.title.trim())
            .filter(|s| !s.is_empty());
        let title = derive_session_title(
            &[db_title, jsonl_title.as_deref(), first_user_text.as_deref()],
            "Pi Desktop",
            conversation_id,
        );
        let models_used: Vec<String> = models_set.into_iter().collect();

        let filtered_turns = filter_turns_since_step(turns, opts.since_step_index);
        let created_at = first_timestamp
            .or_else(|| db_row.map(|r| r.created_at_iso.clone()))
            .unwrap_or_else(now_iso);
        let updated_at = db_row
            .map(|r| r.updated_at_iso.clone())
            .or(last_timestamp)
            .or_else(|| jsonl_path.map(|p| safe_stat_mtime_iso(p)))
            .unwrap_or_else(now_iso);

        let context_md = synthesize_markdown_context(
            self.id(),
            &title,
            conversation_id,
            project_path.as_deref(),
            &models_used,
            &filtered_turns,
        );
        let metadata = if models_used.is_empty() {
            None
        } else {
            Some(json!({ "modelsUsed": models_used }))
        };

        Ok(ExportedSession {
            harness: self.id(),
            conversation_id: conversation_id.to_string(),
            title,
            workspace_paths: project_path.iter().cloned().collect(),
            project_path,
            code_commit_sha: None,
            code_branch: None,
            tags: vec!["pi-desktop".to_string()],
            created_at,
            updated_at,
            turns: filtered_turns,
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
        let (root, db_path, sessions_dir) = self.resolve_dirs(&env);

        let target_cwd = opts
            .target_project_path
            .as_deref()
            .map(|p| resolve_path_lexical(&env, p))
            .unwrap_or_else(|| env.home_dir.clone());
        let target_cwd_str = target_cwd.to_string_lossy().into_owned();

        let launch_command = if env.is_macos {
            format!("open -a \"Pi Desktop\" {}", shell_quote_double(&target_cwd_str))
        } else {
            format!("pi-desktop {}", shell_quote_double(&target_cwd_str))
        };

        if opts.mode == RestoreMode::Handoff || opts.dry_run {
            let cmd = launch_command.clone();
            return create_handoff_restore(
                self.id(),
                self.display_name(),
                snapshot,
                opts,
                Some(move |_handoff_path: &Path, _cwd: &Path| cmd),
                None,
            );
        }

        if env.is_tcc_protected(&root) {
            return Err(AdapterError::TccProtectedPath {
                path: root.display().to_string(),
            });
        }

        let handoff_bundle = materialize_handoff_bundle(&env, snapshot, opts.out_dir.as_deref())?;

        let session_id = if let Some(explicit) = opts.target_conversation_id.as_deref() {
            sanitize_safe_id(explicit)?
        } else {
            let candidate = snapshot
                .head
                .source_conversation_id
                .as_deref()
                .or(snapshot.session.origin_conversation_id.as_deref());
            if snapshot.head.harness == HarnessId::PiDesktop {
                if let Some(cid) = candidate.filter(|c| is_valid_uuid(c)) {
                    cid.trim().to_string()
                } else {
                    Uuid::new_v4().to_string()
                }
            } else {
                Uuid::new_v4().to_string()
            }
        };

        let target_jsonl = sessions_dir.join(format!("{session_id}.jsonl"));
        let existing_db = read_pi_desktop_database(&env, &db_path);
        let exists_in_db = existing_db.sessions.iter().any(|s| s.id == session_id);

        if (target_jsonl.is_file() || exists_in_db) && !opts.force {
            return Err(AdapterError::RestoreFailed {
                harness: self.id(),
                message: format!(
                    "Pi Desktop session \"{session_id}\" already exists under \"{}\". Pass force to overwrite it safely.",
                    root.display()
                ),
            });
        }

        let (jsonl_path, backup_path) = write_pi_desktop_native_session(
            &root,
            &db_path,
            &sessions_dir,
            &session_id,
            &target_cwd_str,
            snapshot,
        )?;

        let mut instr_lines = vec![
            format!(
                "Restored native Pi Desktop session ({} turn(s)) into:",
                snapshot.turns.len()
            ),
            format!("  Transcript: {}", jsonl_path.display()),
            format!("  SQLite DB:  {}", db_path.display()),
        ];
        if let Some(ref bp) = backup_path {
            instr_lines.push(format!("  DB Backup:  {}", bp.display()));
        }
        instr_lines.push(format!("Open in Pi Desktop: {launch_command}"));

        Ok(RestoreResult {
            harness: self.id(),
            mode: RestoreMode::Native,
            conversation_id: Some(session_id),
            native_path: Some(jsonl_path),
            backup_path,
            handoff_path: Some(handoff_bundle.handoff_path),
            launch_command: Some(launch_command),
            instructions: instr_lines.join("\n"),
            warnings: Vec::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use huma_core::hlc::Hlc;
    use huma_core::ids::{ContentHash, HeadId, OrgId, ProjectId, SessionId};
    use huma_core::model::{
        HeadStatus, Session, SessionHead, SessionVisibility, SnapshotKind, SnapshotObject,
        TurnObject,
    };
    use tempfile::TempDir;

    fn make_pi_desktop_snapshot(title: &str, user_text: &str) -> HydratedHeadSnapshot {
        let session_id = SessionId::new_random_v7();
        let head_id = HeadId::new("pc-a", HarnessId::Antigravity, "main");
        let snap_hash = ContentHash::parse("a".repeat(64)).unwrap();
        let created_at = "2026-12-05T10:00:00.000Z".to_string();
        let hlc = Hlc::zero([0u8; 8]);
        HydratedHeadSnapshot {
            session: Session {
                session_id,
                org_id: OrgId::local(),
                project_id: ProjectId::new("git-1111222233334444").unwrap(),
                display_slug: "pd-test".to_string(),
                title: title.to_string(),
                title_hlc: hlc,
                origin_harness: HarnessId::Antigravity,
                origin_conversation_id: Some("863d58a8-1111-2222-3333-444455556666".to_string()),
                origin_device_id: "pc-a".to_string(),
                visibility: SessionVisibility::Private,
                visibility_hlc: hlc,
                archived: false,
                archived_hlc: hlc,
                created_at: created_at.clone(),
                updated_hlc: hlc,
            },
            head: SessionHead {
                session_id,
                head_id: head_id.clone(),
                owner_device_id: "pc-a".to_string(),
                owner_actor_id: None,
                harness: HarnessId::Antigravity,
                source_conversation_id: Some("863d58a8-1111-2222-3333-444455556666".to_string()),
                head_snapshot_hash: Some(snap_hash.clone()),
                tip_turn_hash: None,
                forked_from: None,
                status: HeadStatus::Active,
                turn_count: 1,
                artifact_count: 0,
                has_native_mirror: false,
                native_mirror_hydrated: false,
                native_mirror_redacted: false,
                last_turn_at: Some(created_at.clone()),
                updated_hlc: hlc,
            },
            snapshot: SnapshotObject {
                snapshot_hash: snap_hash,
                session_id,
                head_id,
                parent_snapshot_hash: None,
                tip_turn_hash: None,
                snapshot_kind: SnapshotKind::HeadLatest,
                checkpoint_name: None,
                context_blob_sha256: None,
                artifacts: Vec::new(),
                pack_hash: None,
                created_at: created_at.clone(),
                hlc,
            },
            turns: vec![TurnObject {
                turn_hash: ContentHash::parse("b".repeat(64)).unwrap(),
                session_id,
                parent_turn_ids: Vec::new(),
                seq_hint: 0,
                step_index: Some(0),
                role: TurnRole::User,
                turn_type: TurnType::Message,
                source_harness: HarnessId::Antigravity,
                source_device: "pc-a".to_string(),
                model: None,
                status: TurnStatus::Completed,
                code_provenance: None,
                usage: None,
                content: user_text.to_string(),
                thinking: None,
                tool_calls: Vec::new(),
                pack_hash: None,
                dlp_redactions: 0,
                created_at,
                hlc,
                metadata: None,
            }],
            artifacts: Vec::new(),
            context_markdown: None,
            extra_heads: Vec::new(),
        }
    }

    #[test]
    fn write_pi_desktop_omits_placeholder_and_prefix_titles_and_never_emits_placeholder_session_info()
    {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("pi-desktop");
        let db_path = root.join("pi.sqlite");
        let sessions_dir = root.join("sessions");

        let cases = [
            (
                "pd-placeholder",
                "Antigravity Session 863d58a8",
                "Explain WAL checkpoints in SQLite",
                "",
            ),
            (
                "pd-prefix",
                "Explain WAL checkpoints…",
                "Explain WAL checkpoints in SQLite",
                "",
            ),
            (
                "pd-distinct",
                "SQLite WAL Deep Dive",
                "Explain WAL checkpoints in SQLite",
                "SQLite WAL Deep Dive",
            ),
        ];

        for (sid, title, user_text, expected_db_title) in cases {
            let snap = make_pi_desktop_snapshot(title, user_text);
            let (jsonl_path, _) = write_pi_desktop_native_session(
                &root,
                &db_path,
                &sessions_dir,
                sid,
                "/tmp/proj",
                &snap,
            )
            .unwrap();
            let raw_jsonl = fs::read_to_string(&jsonl_path).unwrap();
            assert!(!raw_jsonl.contains("\"session_info\""));
            let conn = Connection::open(&db_path).unwrap();
            let stored_title: String = conn
                .query_row("SELECT title FROM sessions WHERE id = ?1", [sid], |r| {
                    r.get(0)
                })
                .unwrap();
            assert_eq!(stored_title, expected_db_title);
        }
    }
}
