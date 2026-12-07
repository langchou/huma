//! Tier 2 Adapter #2: `workbuddy` (WorkBuddy Desktop).
//!
//! Features:
//! - Honors `WORKBUDDY_DIR` env override or probes `~/.workbuddy`, `~/Library/Application Support/WorkBuddy`,
//!   and `~/.config/workbuddy`
//! - Read-only WAL-safe SQLite snapshot reader for `workbuddy.db` (`sessions` table, soft-delete
//!   filtering where `deleted_at > 0`, `custom_title`/`title`/`model`/`space_id` enrichment)
//! - Full WorkBuddy / OpenAI Agents SDK JSONL parser (`session-meta`, `ai-title`, `reasoning`,
//!   `function_call`, `function_call_result`, `message`, ignoring `.file-rollback.jsonl` & empty retry stubs)
//! - Native bidirectional restore writing atomic JSONL + upserting `workbuddy.db` (`sessions` preserving
//!   Machine B's signed-in `user_id` + `workspaces`), DB backup, collision guard, multi-head
//!   `target_conversation_id` coexistence, and `RestoreMode::Handoff`
//! - Reused by `workbuddy_family` (`workbuddy-ai`, `codebuddy`)

use crate::error::{AdapterError, AdapterResult};
use crate::generic::handoff::{create_handoff_restore, materialize_handoff_bundle};
use crate::generic::sqlite_driver::{
    list_sqlite_columns, list_sqlite_tables, sql_value_to_json, with_readonly_sqlite_or_default,
};
use crate::generic::utils::{
    atomic_write_file, backup_existing_file, filter_turns_since_step, is_valid_uuid,
    normalize_timestamp, now_iso, parse_timestamp_ms, paths_match_project, resolve_path_lexical,
    safe_stat_mtime_iso, safe_stat_mtime_ms, sanitize_safe_id, shell_quote_double,
    synthesize_markdown_context, truncate_with_ellipsis,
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
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;
use uuid::Uuid;

#[derive(Debug, Clone, Default)]
pub struct WorkBuddyAdapter {
    pub workbuddy_dir_override: Option<PathBuf>,
    pub default_env: Option<AdapterEnv>,
}

impl WorkBuddyAdapter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_dir(workbuddy_dir: PathBuf) -> Self {
        Self {
            workbuddy_dir_override: Some(workbuddy_dir),
            default_env: None,
        }
    }

    pub fn with_env(env: AdapterEnv) -> Self {
        Self {
            workbuddy_dir_override: None,
            default_env: Some(env),
        }
    }

    fn effective_env(&self, override_env: Option<&AdapterEnv>) -> AdapterEnv {
        override_env
            .cloned()
            .or_else(|| self.default_env.clone())
            .unwrap_or_else(AdapterEnv::current)
    }

    /// Returns `(workbuddy_dir, db_path, projects_dir, sessions_dir)`.
    pub fn resolve_dirs(&self, env: &AdapterEnv) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
        let workbuddy_dir = if let Some(ref custom) = self.workbuddy_dir_override {
            custom.clone()
        } else if let Some(env_dir) = env.env_var("WORKBUDDY_DIR") {
            resolve_path_lexical(env, env_dir)
        } else {
            resolve_default_workbuddy_dir(env)
        };
        let db_path = workbuddy_dir.join("workbuddy.db");
        let projects_dir = workbuddy_dir.join("projects");
        let sessions_dir = workbuddy_dir.join("sessions");
        (workbuddy_dir, db_path, projects_dir, sessions_dir)
    }

    fn find_all_transcript_files(&self, env: &AdapterEnv) -> BTreeMap<String, PathBuf> {
        let (workbuddy_dir, _, projects_dir, sessions_dir) = self.resolve_dirs(env);
        let mut map = BTreeMap::new();
        if env.is_tcc_protected(&workbuddy_dir) {
            return map;
        }

        let scan_root = |root_dir: &Path, map: &mut BTreeMap<String, PathBuf>| {
            if env.is_tcc_protected(root_dir) || !root_dir.is_dir() {
                return;
            }
            let Ok(entries) = fs::read_dir(root_dir) else {
                return;
            };
            for entry in entries.flatten() {
                let Ok(ft) = entry.file_type() else {
                    continue;
                };
                let name = entry.file_name().to_string_lossy().into_owned();
                let full = entry.path();
                if ft.is_dir() {
                    if name == "tool-results" {
                        continue;
                    }
                    let Ok(sub_entries) = fs::read_dir(&full) else {
                        continue;
                    };
                    for sub in sub_entries.flatten() {
                        let Ok(sft) = sub.file_type() else {
                            continue;
                        };
                        if !sft.is_file() {
                            continue;
                        }
                        let sub_name = sub.file_name().to_string_lossy().into_owned();
                        if sub_name.ends_with(".jsonl")
                            && !sub_name.ends_with(".file-rollback.jsonl")
                        {
                            let stem = sub_name.trim_end_matches(".jsonl").to_string();
                            map.insert(stem, sub.path());
                        }
                    }
                } else if ft.is_file()
                    && name.ends_with(".jsonl")
                    && !name.ends_with(".file-rollback.jsonl")
                {
                    let stem = name.trim_end_matches(".jsonl").to_string();
                    map.insert(stem, full);
                }
            }
        };

        scan_root(&projects_dir, &mut map);
        scan_root(&sessions_dir, &mut map);
        map
    }
}

fn resolve_default_workbuddy_dir(env: &AdapterEnv) -> PathBuf {
    let candidates = [
        env.home_dir.join(".workbuddy"),
        env.home_dir
            .join("Library")
            .join("Application Support")
            .join("WorkBuddy"),
        env.home_dir.join(".config").join("workbuddy"),
    ];
    for cand in &candidates {
        if env.is_tcc_protected(cand) {
            continue;
        }
        if cand.join("workbuddy.db").exists() || cand.join("projects").exists() {
            return cand.clone();
        }
    }
    for cand in &candidates {
        if env.is_tcc_protected(cand) {
            continue;
        }
        if cand.exists() {
            return cand.clone();
        }
    }
    candidates[0].clone()
}

/// Encodes an absolute workspace path into WorkBuddy's `~/.workbuddy/projects/<encoded>/`
/// directory name (strips leading slashes and replaces `/`, `\`, `:` with `-`).
pub fn encode_workbuddy_project_path(env: &AdapterEnv, abs_path: &Path) -> String {
    let resolved = resolve_path_lexical(env, abs_path);
    let raw = resolved.to_string_lossy();
    let stripped = raw.trim_start_matches(['/', '\\']);
    stripped
        .chars()
        .map(|ch| match ch {
            '/' | '\\' | ':' => '-',
            other => other,
        })
        .collect()
}

#[derive(Debug, Clone)]
pub struct WorkBuddySessionDbRow {
    pub id: String,
    pub cwd: Option<String>,
    pub user_id: String,
    pub title: Option<String>,
    pub custom_title: Option<String>,
    pub status: String,
    pub created_at_iso: String,
    pub updated_at_iso: String,
    pub is_deleted: bool,
    pub mode: Option<String>,
    pub model: Option<String>,
    pub space_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ParsedWorkBuddyTranscript {
    pub session_id: String,
    pub file_path: PathBuf,
    pub cwd: Option<String>,
    pub ai_title: Option<String>,
    pub turns: Vec<ExportedTurn>,
    pub models_used: Vec<String>,
    pub first_timestamp: Option<String>,
    pub last_timestamp: Option<String>,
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

/// Strictly read-only WAL-safe reader for `~/.workbuddy/workbuddy.db` (`sessions` table).
pub fn read_workbuddy_sessions_db(
    env: &AdapterEnv,
    workbuddy_dir: &Path,
) -> Vec<WorkBuddySessionDbRow> {
    let db_path = workbuddy_dir.join("workbuddy.db");
    if env.is_tcc_protected(workbuddy_dir) || env.is_tcc_protected(&db_path) || !db_path.is_file() {
        return Vec::new();
    }

    with_readonly_sqlite_or_default(&db_path, Vec::new(), |conn| {
        let tables = list_sqlite_tables(conn);
        if !tables.contains("sessions") {
            return Ok(Vec::new());
        }
        let col_names = list_sqlite_columns(conn, "sessions");
        if !col_names.contains("id") {
            return Ok(Vec::new());
        }

        let sel = |col: &str, fallback: &str| -> String {
            if col_names.contains(col) {
                col.to_string()
            } else {
                format!("{fallback} AS {col}")
            }
        };
        let order_clause = if col_names.contains("updated_at") {
            " ORDER BY updated_at DESC"
        } else {
            ""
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
             FROM sessions{order_clause}",
            sel("cwd", "NULL"),
            sel("user_id", "'local'"),
            sel("title", "NULL"),
            sel("custom_title", "NULL"),
            sel("status", "'completed'"),
            sel("created_at", "NULL"),
            sel("updated_at", "NULL"),
            sel("last_activity_at", "NULL"),
            sel("deleted_at", "NULL"),
            sel("mode", "NULL"),
            sel("model", "NULL"),
            sel("space_id", "NULL"),
        );

        let mut stmt = conn.prepare(&sql)?;
        let mut rows = stmt.query([])?;
        let now = now_iso();
        let mut out = Vec::new();

        while let Some(row) = rows.next()? {
            let id = match row.get_ref(0).ok().map(sql_value_to_json) {
                Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
                Some(Value::Number(n)) => n.to_string(),
                _ => continue,
            };
            let cwd = json_opt_trimmed(row.get_ref(1).ok().map(sql_value_to_json));
            let user_id = json_opt_trimmed(row.get_ref(2).ok().map(sql_value_to_json))
                .unwrap_or_else(|| "local".to_string());
            let title = json_opt_trimmed(row.get_ref(3).ok().map(sql_value_to_json));
            let custom_title = json_opt_trimmed(row.get_ref(4).ok().map(sql_value_to_json));
            let status = json_opt_trimmed(row.get_ref(5).ok().map(sql_value_to_json))
                .unwrap_or_else(|| "completed".to_string());
            let created_val = row.get_ref(6).ok().map(sql_value_to_json);
            let updated_val = row.get_ref(7).ok().map(sql_value_to_json);
            let last_act_val = row.get_ref(8).ok().map(sql_value_to_json);
            let deleted_val = row.get_ref(9).ok().map(sql_value_to_json);
            let mode = json_opt_trimmed(row.get_ref(10).ok().map(sql_value_to_json));
            let model = json_opt_trimmed(row.get_ref(11).ok().map(sql_value_to_json));
            let space_id = json_opt_trimmed(row.get_ref(12).ok().map(sql_value_to_json));

            let created_at_iso = created_val
                .as_ref()
                .and_then(normalize_timestamp)
                .unwrap_or_else(|| now.clone());
            let updated_at_iso = last_act_val
                .as_ref()
                .and_then(normalize_timestamp)
                .or_else(|| updated_val.as_ref().and_then(normalize_timestamp))
                .unwrap_or_else(|| created_at_iso.clone());

            // In WorkBuddy SQLite, NULL or -1 indicates active; > 0 epoch ms indicates soft-deleted
            let is_deleted = match deleted_val {
                Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f.is_finite() && f > 0.0),
                Some(Value::String(s)) => s.trim().parse::<f64>().is_ok_and(|f| f.is_finite() && f > 0.0),
                _ => false,
            };

            out.push(WorkBuddySessionDbRow {
                id,
                cwd,
                user_id,
                title,
                custom_title,
                status,
                created_at_iso,
                updated_at_iso,
                is_deleted,
                mode,
                model,
                space_id,
            });
        }
        Ok(out)
    })
}

fn extract_text_from_blocks(val: Option<&Value>) -> String {
    match val {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| {
                let s = match item {
                    Value::String(s) => s.clone(),
                    Value::Object(map) => map
                        .get("text")
                        .and_then(Value::as_str)
                        .or_else(|| map.get("thinking").and_then(Value::as_str))
                        .unwrap_or("")
                        .to_string(),
                    _ => String::new(),
                };
                if s.trim().is_empty() {
                    None
                } else {
                    Some(s)
                }
            })
            .collect::<Vec<_>>()
            .join("\n\n"),
        _ => String::new(),
    }
}

fn format_tool_result_text(output: Option<&Value>) -> String {
    match output {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Object(map)) => {
            if let Some(t) = map.get("text").and_then(Value::as_str) {
                return t.to_string();
            }
            if let Some(c) = map.get("content").and_then(Value::as_str) {
                return c.to_string();
            }
            if let Some(c @ Value::Array(_)) = map.get("content") {
                let extracted = extract_text_from_blocks(Some(c));
                if !extracted.is_empty() {
                    return extracted;
                }
            }
            serde_json::to_string(&Value::Object(map.clone())).unwrap_or_default()
        }
        Some(other) => serde_json::to_string(other).unwrap_or_default(),
    }
}

fn parse_workbuddy_usage(raw: Option<&Value>) -> Option<TokenUsage> {
    let map = raw?.as_object()?;
    let val_to_u64 = |v: &Value| -> Option<u64> {
        if let Some(u) = v.as_u64() {
            return Some(u);
        }
        if let Some(f) = v.as_f64() {
            if f.is_finite() && f >= 0.0 {
                return Some(f.floor() as u64);
            }
        }
        None
    };
    let num = |keys: &[&str]| -> Option<u64> {
        for key in keys {
            if let Some(u) = map.get(*key).and_then(val_to_u64) {
                return Some(u);
            }
        }
        None
    };

    let raw_input_tokens = num(&["input_tokens", "inputTokens"]);
    let output_tokens = num(&["output_tokens", "outputTokens"]);
    let mut cache_read_tokens = num(&["cache_read_input_tokens", "cacheReadTokens"]);
    if cache_read_tokens.is_none() {
        for details_key in ["inputTokensDetails", "input_tokens_details"] {
            let Some(details) = map.get(details_key) else {
                continue;
            };
            let extracted = match details {
                Value::Object(obj) => obj
                    .get("cached_tokens")
                    .or_else(|| obj.get("cachedTokens"))
                    .and_then(val_to_u64),
                Value::Array(items) => {
                    let mut sum = 0u64;
                    let mut found = false;
                    for item in items {
                        if let Some(u) = item
                            .as_object()
                            .and_then(|obj| {
                                obj.get("cached_tokens").or_else(|| obj.get("cachedTokens"))
                            })
                            .and_then(val_to_u64)
                        {
                            sum = sum.saturating_add(u);
                            found = true;
                        }
                    }
                    found.then_some(sum)
                }
                _ => None,
            };
            if extracted.is_some() {
                cache_read_tokens = extracted;
                break;
            }
        }
    }
    let raw_total_tokens = num(&["total_tokens", "totalTokens"]);

    // WorkBuddy emits OpenAI-inclusive `input_tokens` (already includes `cache_read_input_tokens`,
    // so `total_tokens == input_tokens + output_tokens`). Normalize `TokenUsage.input_tokens` to
    // non-cached input tokens so it matches Anthropic / Pi / Antigravity semantics and never
    // double-counts cache reads when summed or serialized cross-agent.
    let input_tokens = match (
        raw_input_tokens,
        output_tokens,
        cache_read_tokens,
        raw_total_tokens,
    ) {
        (Some(inp), Some(out), Some(cr), Some(tot))
            if cr > 0 && cr <= inp && tot == inp.saturating_add(out) =>
        {
            Some(inp - cr)
        }
        _ => raw_input_tokens,
    };

    let total_tokens = raw_total_tokens.or_else(|| {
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

fn derive_workbuddy_title(
    custom_title: Option<&str>,
    db_title: Option<&str>,
    ai_title: Option<&str>,
    first_user_text: Option<&str>,
    session_id: &str,
) -> String {
    for cand in [custom_title, db_title, ai_title].into_iter().flatten() {
        let trimmed = cand.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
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
    let short: String = session_id.chars().take(8).collect();
    format!("WorkBuddy Session {short}")
}

/// Parses a WorkBuddy / CodeBuddy / WorkBuddy AI JSONL session transcript file.
pub fn parse_workbuddy_session_file(
    file_path: &Path,
    opts: &ExportOptions,
) -> AdapterResult<ParsedWorkBuddyTranscript> {
    let raw_text = fs::read_to_string(file_path)?;

    let mut session_id = file_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "session".to_string());
    let mut cwd: Option<String> = None;
    let mut ai_title: Option<String> = None;
    let mut first_timestamp: Option<String> = None;
    let mut last_timestamp: Option<String> = None;

    let mut models_set: BTreeSet<String> = BTreeSet::new();
    let mut turns: Vec<ExportedTurn> = Vec::new();
    let mut tool_call_index: HashMap<String, (usize, usize)> = HashMap::new();
    let mut pending_thinking_parts: Vec<String> = Vec::new();
    let mut seq: u64 = 0;

    let consume_pending_thinking = |parts: &mut Vec<String>| -> Option<String> {
        if parts.is_empty() {
            return None;
        }
        let joined = parts.join("\n\n").trim().to_string();
        parts.clear();
        if joined.is_empty() {
            None
        } else {
            Some(joined)
        }
    };

    for line in raw_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(Value::Object(entry)) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };

        if let Some(sid) = entry
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            session_id = sid.to_string();
        }
        if cwd.is_none() {
            if let Some(c) = entry
                .get("cwd")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                cwd = Some(c.to_string());
            }
        }

        let ts = entry.get("timestamp").and_then(normalize_timestamp);
        if let Some(ref t) = ts {
            if first_timestamp.is_none() {
                first_timestamp = Some(t.clone());
            }
            last_timestamp = Some(t.clone());
        }

        let entry_type = entry.get("type").and_then(Value::as_str).unwrap_or("");
        if entry_type == "session-meta" {
            continue;
        }
        if entry_type == "ai-title" {
            if let Some(t) = entry
                .get("aiTitle")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                ai_title = Some(t.to_string());
            }
            continue;
        }

        let provider_data = entry.get("providerData").and_then(Value::as_object);
        let entry_model = provider_data
            .and_then(|pd| pd.get("model").or_else(|| pd.get("requestModelId")))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        if let Some(ref m) = entry_model {
            models_set.insert(m.clone());
        }

        let usage_raw = entry
            .get("message")
            .and_then(Value::as_object)
            .and_then(|m| m.get("usage"))
            .or_else(|| provider_data.and_then(|pd| pd.get("usage")));

        if entry_type == "reasoning" {
            let raw_r = extract_text_from_blocks(entry.get("rawContent"))
                .trim()
                .to_string();
            let content_r = extract_text_from_blocks(entry.get("content"))
                .trim()
                .to_string();
            let reasoning = if !raw_r.is_empty() { raw_r } else { content_r };
            if !reasoning.is_empty() {
                pending_thinking_parts.push(reasoning);
            }
            continue;
        }

        if entry_type == "function_call" {
            let Some(name) = entry
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let parsed_args = match entry.get("arguments") {
                Some(Value::String(s)) => {
                    serde_json::from_str::<Value>(s).unwrap_or_else(|_| Value::String(s.clone()))
                }
                Some(other) => other.clone(),
                None => Value::Null,
            };
            let args = if parsed_args.is_null() {
                None
            } else {
                Some(parsed_args)
            };

            let call_id = entry
                .get("callId")
                .or_else(|| entry.get("id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);

            let tc = ToolCall {
                id: call_id.clone(),
                name: name.to_string(),
                arguments: args,
                output: None,
                error: None,
            };

            let thinking = consume_pending_thinking(&mut pending_thinking_parts);
            let usage = parse_workbuddy_usage(usage_raw);

            seq += 1;
            let turn_idx = turns.len();
            if let Some(cid) = call_id {
                tool_call_index.insert(cid, (turn_idx, 0));
            }
            turns.push(ExportedTurn {
                step_index: Some(seq),
                role: TurnRole::Assistant,
                turn_type: TurnType::ToolCall,
                content: format!("[Tool call: {name}]"),
                thinking,
                tool_calls: vec![tc],
                model: entry_model,
                status: TurnStatus::Completed,
                usage,
                code_provenance: None,
                created_at: ts.unwrap_or_else(now_iso),
                native_turn_id: entry
                    .get("id")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                native_parent_turn_id: entry
                    .get("parentId")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                metadata: None,
            });
            continue;
        }

        if entry_type == "function_call_result" {
            let call_id = entry
                .get("callId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let status_raw = entry.get("status").and_then(Value::as_str).unwrap_or("");
            let is_err = status_raw == "failed" || status_raw == "error";
            let out_text = format_tool_result_text(entry.get("output"))
                .trim()
                .to_string();

            if let Some(cid) = call_id {
                if let Some(&(t_idx, tc_idx)) = tool_call_index.get(cid) {
                    if let Some(turn) = turns.get_mut(t_idx) {
                        if let Some(tc) = turn.tool_calls.get_mut(tc_idx) {
                            if is_err {
                                tc.error = Some(if out_text.is_empty() {
                                    "Tool call failed".to_string()
                                } else {
                                    out_text.clone()
                                });
                            } else {
                                tc.output = entry
                                    .get("output")
                                    .filter(|v| !v.is_null())
                                    .cloned()
                                    .or_else(|| {
                                        (!out_text.is_empty())
                                            .then(|| Value::String(out_text.clone()))
                                    });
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
                    native_turn_id: entry
                        .get("id")
                        .and_then(Value::as_str)
                        .map(ToString::to_string),
                    native_parent_turn_id: entry
                        .get("parentId")
                        .and_then(Value::as_str)
                        .map(ToString::to_string),
                    metadata: None,
                });
            }
            continue;
        }

        if entry_type == "message" {
            let role_raw = entry.get("role").and_then(Value::as_str).unwrap_or("");
            if role_raw == "system" {
                if opts.include_system_messages {
                    let sys_text = extract_text_from_blocks(entry.get("content"))
                        .trim()
                        .to_string();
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
                            native_turn_id: entry
                                .get("id")
                                .and_then(Value::as_str)
                                .map(ToString::to_string),
                            native_parent_turn_id: entry
                                .get("parentId")
                                .and_then(Value::as_str)
                                .map(ToString::to_string),
                            metadata: None,
                        });
                    }
                }
                continue;
            }

            let role = match role_raw {
                "user" => TurnRole::User,
                "assistant" => TurnRole::Assistant,
                _ => continue,
            };

            let content = extract_text_from_blocks(entry.get("content"))
                .trim()
                .to_string();
            let thinking = if role == TurnRole::Assistant {
                consume_pending_thinking(&mut pending_thinking_parts)
            } else {
                None
            };
            if content.is_empty() && thinking.is_none() {
                continue;
            }

            let usage = if role == TurnRole::Assistant {
                parse_workbuddy_usage(usage_raw)
            } else {
                None
            };
            let status = match entry.get("status").and_then(Value::as_str) {
                Some("failed") | Some("error") => TurnStatus::Error,
                Some("cancelled") | Some("canceled") => TurnStatus::Cancelled,
                _ => TurnStatus::Completed,
            };

            seq += 1;
            turns.push(ExportedTurn {
                step_index: Some(seq),
                role,
                turn_type: TurnType::Message,
                content: if content.is_empty() {
                    "[Thinking]".to_string()
                } else {
                    content
                },
                thinking,
                tool_calls: Vec::new(),
                model: if role == TurnRole::Assistant {
                    entry_model
                } else {
                    None
                },
                status,
                usage,
                code_provenance: None,
                created_at: ts.unwrap_or_else(now_iso),
                native_turn_id: entry
                    .get("id")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                native_parent_turn_id: entry
                    .get("parentId")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                metadata: None,
            });
        }
    }

    Ok(ParsedWorkBuddyTranscript {
        session_id,
        file_path: file_path.to_path_buf(),
        cwd,
        ai_title,
        turns,
        models_used: models_set.into_iter().collect(),
        first_timestamp,
        last_timestamp,
    })
}

fn is_synthetic_tool_placeholder(content: &str, tool_calls: &[ToolCall]) -> bool {
    if tool_calls.is_empty() {
        return false;
    }
    let trimmed = content.trim();
    ((trimmed.starts_with("[Tool call:") || trimmed.starts_with("[Tool calls:"))
        && trimmed.ends_with(']'))
        || trimmed == "[Thinking]"
}

fn to_epoch_ms(iso: &str) -> i64 {
    parse_timestamp_ms(iso).unwrap_or_else(|| chrono::Utc::now().timestamp_millis())
}

fn write_workbuddy_native_session(
    workbuddy_dir: &Path,
    target_file: &Path,
    session_id: &str,
    target_cwd_str: &str,
    snapshot: &HydratedHeadSnapshot,
) -> AdapterResult<Option<PathBuf>> {
    let db_path = workbuddy_dir.join("workbuddy.db");
    let backup_path = backup_existing_file(workbuddy_dir, &db_path, "workbuddy", ".db")?;

    let created_at_ms = to_epoch_ms(&snapshot.session.created_at);
    let updated_at_ms = to_epoch_ms(&snapshot.snapshot.created_at);

    let mut lines: Vec<String> = Vec::new();
    lines.push(serde_json::to_string(&json!({
        "type": "session-meta",
        "id": Uuid::new_v4().to_string(),
        "sessionId": session_id,
        "timestamp": created_at_ms,
        "meta": {
            "codebuddy.ai/hostKind": "workbuddy"
        }
    }))?);

    let title_trimmed = snapshot.session.title.trim();
    if !title_trimmed.is_empty() {
        lines.push(serde_json::to_string(&json!({
            "timestamp": created_at_ms,
            "type": "ai-title",
            "aiTitle": title_trimmed,
            "sessionId": session_id,
            "cwd": target_cwd_str,
        }))?);
    }

    let mut prev_id: Option<String> = None;
    let mut last_model: Option<String> = None;

    for turn in &snapshot.turns {
        if !matches!(turn.role, TurnRole::User | TurnRole::Assistant) {
            continue;
        }
        let ts_ms = to_epoch_ms(&turn.created_at);

        if turn.role == TurnRole::User {
            let user_id = Uuid::new_v4().to_string();
            let mut rec = Map::new();
            rec.insert("id".into(), Value::String(user_id.clone()));
            if let Some(ref pid) = prev_id {
                rec.insert("parentId".into(), Value::String(pid.clone()));
            }
            rec.insert("timestamp".into(), json!(ts_ms));
            rec.insert("type".into(), Value::String("message".into()));
            rec.insert("role".into(), Value::String("user".into()));
            rec.insert(
                "content".into(),
                json!([{ "type": "input_text", "text": turn.content }]),
            );
            rec.insert("providerData".into(), json!({ "agent": "craft" }));
            rec.insert("sessionId".into(), Value::String(session_id.to_string()));
            rec.insert("cwd".into(), Value::String(target_cwd_str.to_string()));
            lines.push(serde_json::to_string(&Value::Object(rec))?);
            prev_id = Some(user_id);
            continue;
        }

        if let Some(m) = turn
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            last_model = Some(m.to_string());
        }

        let usage_obj = turn.usage.as_ref().map(|u| {
            let non_cached_input = u.input_tokens.unwrap_or(0);
            let output = u.output_tokens.unwrap_or(0);
            let cache_read = u.cache_read_tokens.unwrap_or(0);
            // Emit WorkBuddy's native OpenAI-inclusive wire format (`input_tokens` includes
            // `cache_read_input_tokens`, `total_tokens == input_tokens + output_tokens`) so
            // standalone export -> restore -> export round-trips stay idempotent.
            let wire_input = non_cached_input.saturating_add(cache_read);
            let total = wire_input.saturating_add(output);
            let mut m = Map::new();
            m.insert("input_tokens".into(), json!(wire_input));
            m.insert("output_tokens".into(), json!(output));
            if let Some(cr) = u.cache_read_tokens {
                m.insert("cache_read_input_tokens".into(), json!(cr));
            }
            m.insert("total_tokens".into(), json!(total));
            Value::Object(m)
        });

        let make_provider_data = |model: Option<&str>| -> Value {
            let mut pd = Map::new();
            pd.insert("agent".into(), Value::String("craft".into()));
            if let Some(m) = model {
                pd.insert("model".into(), Value::String(m.to_string()));
            }
            Value::Object(pd)
        };

        if let Some(ref thinking) = turn.thinking {
            if !thinking.trim().is_empty() {
                let reasoning_id = Uuid::new_v4().to_string();
                let mut rec = Map::new();
                rec.insert("id".into(), Value::String(reasoning_id.clone()));
                if let Some(ref pid) = prev_id {
                    rec.insert("parentId".into(), Value::String(pid.clone()));
                }
                rec.insert("timestamp".into(), json!(ts_ms));
                rec.insert("type".into(), Value::String("reasoning".into()));
                rec.insert(
                    "providerData".into(),
                    make_provider_data(turn.model.as_deref()),
                );
                rec.insert("content".into(), json!([]));
                rec.insert(
                    "rawContent".into(),
                    json!([{ "type": "reasoning_text", "text": thinking }]),
                );
                rec.insert("sessionId".into(), Value::String(session_id.to_string()));
                rec.insert("cwd".into(), Value::String(target_cwd_str.to_string()));
                lines.push(serde_json::to_string(&Value::Object(rec))?);
                prev_id = Some(reasoning_id);
            }
        }

        let has_tool_calls = !turn.tool_calls.is_empty();
        let clean_text = if is_synthetic_tool_placeholder(&turn.content, &turn.tool_calls) {
            ""
        } else {
            turn.content.trim()
        };

        for (i, tc) in turn.tool_calls.iter().enumerate() {
            let call_entry_id = Uuid::new_v4().to_string();
            let call_id = tc
                .id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| format!("call_{}", &Uuid::new_v4().simple().to_string()[..8]));
            let serialized_args = match tc.arguments.as_ref() {
                Some(Value::String(s)) => s.clone(),
                Some(other) => serde_json::to_string(other).unwrap_or_else(|_| "{}".to_string()),
                None => "{}".to_string(),
            };

            let mut fc = Map::new();
            fc.insert("id".into(), Value::String(call_entry_id.clone()));
            if let Some(ref pid) = prev_id {
                fc.insert("parentId".into(), Value::String(pid.clone()));
            }
            fc.insert("timestamp".into(), json!(ts_ms));
            fc.insert("type".into(), Value::String("function_call".into()));
            fc.insert(
                "providerData".into(),
                make_provider_data(turn.model.as_deref()),
            );
            fc.insert("callId".into(), Value::String(call_id.clone()));
            fc.insert("name".into(), Value::String(tc.name.clone()));
            fc.insert("arguments".into(), Value::String(serialized_args));
            if i == 0 && clean_text.is_empty() {
                if let Some(ref u) = usage_obj {
                    fc.insert("message".into(), json!({ "usage": u }));
                }
            }
            fc.insert("sessionId".into(), Value::String(session_id.to_string()));
            fc.insert("cwd".into(), Value::String(target_cwd_str.to_string()));
            lines.push(serde_json::to_string(&Value::Object(fc))?);
            prev_id = Some(call_entry_id);

            if tc.output.is_some() || tc.error.is_some() {
                let result_entry_id = Uuid::new_v4().to_string();
                let out_val = if let Some(ref err) = tc.error {
                    Value::String(err.clone())
                } else {
                    tc.output.clone().unwrap_or(Value::Null)
                };
                let mut fcr = Map::new();
                fcr.insert("id".into(), Value::String(result_entry_id.clone()));
                if let Some(ref pid) = prev_id {
                    fcr.insert("parentId".into(), Value::String(pid.clone()));
                }
                fcr.insert("timestamp".into(), json!(ts_ms));
                fcr.insert("type".into(), Value::String("function_call_result".into()));
                fcr.insert("name".into(), Value::String(tc.name.clone()));
                fcr.insert("callId".into(), Value::String(call_id));
                fcr.insert(
                    "status".into(),
                    Value::String(if tc.error.is_some() {
                        "failed".into()
                    } else {
                        "completed".into()
                    }),
                );
                fcr.insert("output".into(), out_val);
                fcr.insert(
                    "providerData".into(),
                    make_provider_data(turn.model.as_deref()),
                );
                fcr.insert("sessionId".into(), Value::String(session_id.to_string()));
                fcr.insert("cwd".into(), Value::String(target_cwd_str.to_string()));
                lines.push(serde_json::to_string(&Value::Object(fcr))?);
                prev_id = Some(result_entry_id);
            }
        }

        if !clean_text.is_empty() || (!has_tool_calls && turn.thinking.is_none()) {
            let msg_id = Uuid::new_v4().to_string();
            let text_body = if !clean_text.is_empty() {
                clean_text
            } else {
                turn.content.as_str()
            };
            let mut rec = Map::new();
            rec.insert("id".into(), Value::String(msg_id.clone()));
            if let Some(ref pid) = prev_id {
                rec.insert("parentId".into(), Value::String(pid.clone()));
            }
            rec.insert("timestamp".into(), json!(ts_ms));
            rec.insert("type".into(), Value::String("message".into()));
            rec.insert("role".into(), Value::String("assistant".into()));
            rec.insert(
                "status".into(),
                Value::String(if turn.status == TurnStatus::Error {
                    "failed".into()
                } else {
                    "completed".into()
                }),
            );
            rec.insert(
                "content".into(),
                json!([{ "type": "output_text", "text": text_body }]),
            );
            rec.insert(
                "providerData".into(),
                make_provider_data(turn.model.as_deref()),
            );
            if let Some(ref u) = usage_obj {
                rec.insert("message".into(), json!({ "usage": u }));
            }
            rec.insert("sessionId".into(), Value::String(session_id.to_string()));
            rec.insert("cwd".into(), Value::String(target_cwd_str.to_string()));
            lines.push(serde_json::to_string(&Value::Object(rec))?);
            prev_id = Some(msg_id);
        }
    }

    // 1. Atomically write JSONL transcript
    let mut payload = lines.join("\n");
    payload.push('\n');
    atomic_write_file(target_file, payload.as_bytes())?;

    // 2. Upsert workbuddy.db (`sessions` and `workspaces`)
    if let Some(parent) = db_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut conn = Connection::open(&db_path)?;
    let _ = conn.busy_timeout(Duration::from_millis(3000));
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS sessions (
            id TEXT PRIMARY KEY,
            cwd TEXT NOT NULL,
            user_id TEXT NOT NULL,
            title TEXT,
            custom_title TEXT,
            status TEXT NOT NULL DEFAULT 'Completed',
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL,
            deleted_at INTEGER,
            is_playground INTEGER NOT NULL DEFAULT 0,
            source_mode TEXT,
            is_background_automation INTEGER,
            mode TEXT,
            model TEXT,
            last_activity_at INTEGER,
            transport TEXT NOT NULL DEFAULT 'local',
            unread INTEGER NOT NULL DEFAULT 0,
            space_id TEXT
        );
        CREATE TABLE IF NOT EXISTS workspaces (
            path TEXT PRIMARY KEY,
            last_opened_at INTEGER NOT NULL
        );",
    )?;

    let tx = conn.transaction()?;
    let resolved_user_id: String = tx
        .query_row(
            "SELECT user_id FROM sessions WHERE user_id IS NOT NULL AND user_id != '' ORDER BY updated_at DESC LIMIT 1",
            [],
            |r| r.get::<_, String>(0),
        )
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "local".to_string());

    let existing_cols = list_sqlite_columns(&tx, "sessions");
    let candidate_fields: Vec<(&str, Box<dyn ToSql>)> = vec![
        ("id", Box::new(session_id.to_string())),
        ("cwd", Box::new(target_cwd_str.to_string())),
        ("user_id", Box::new(resolved_user_id)),
        ("title", Box::new(snapshot.session.title.clone())),
        ("status", Box::new("completed".to_string())),
        ("created_at", Box::new(created_at_ms)),
        ("updated_at", Box::new(updated_at_ms)),
        ("deleted_at", Box::new(Option::<i64>::None)),
        ("is_playground", Box::new(0_i64)),
        ("source_mode", Box::new("craft".to_string())),
        ("mode", Box::new("craft".to_string())),
        ("model", Box::new(last_model)),
        ("last_activity_at", Box::new(updated_at_ms)),
        ("transport", Box::new("local".to_string())),
        ("unread", Box::new(0_i64)),
    ];

    let mut cols: Vec<&str> = Vec::new();
    let mut vals: Vec<Box<dyn ToSql>> = Vec::new();
    for (name, val) in candidate_fields {
        if existing_cols.contains(name) {
            cols.push(name);
            vals.push(val);
        }
    }

    let placeholders: Vec<String> = (1..=cols.len()).map(|i| format!("?{i}")).collect();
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
    {
        let refs: Vec<&dyn ToSql> = vals.iter().map(|b| b.as_ref()).collect();
        tx.execute(&upsert_sql, refs.as_slice())?;
    }

    let tables = list_sqlite_tables(&tx);
    if tables.contains("workspaces") {
        tx.execute(
            "INSERT INTO workspaces (path, last_opened_at) VALUES (?1, ?2)
             ON CONFLICT(path) DO UPDATE SET last_opened_at = excluded.last_opened_at",
            params![target_cwd_str, updated_at_ms],
        )?;
    }

    tx.commit()?;
    Ok(backup_path)
}

#[async_trait::async_trait]
impl HarnessAdapter for WorkBuddyAdapter {
    fn id(&self) -> HarnessId {
        HarnessId::Workbuddy
    }

    fn display_name(&self) -> &'static str {
        "WorkBuddy"
    }

    async fn detect(&self, env: &AdapterEnv) -> AdapterResult<HarnessDetection> {
        let (workbuddy_dir, db_path, projects_dir, _) = self.resolve_dirs(env);
        if !env.is_tcc_protected(&projects_dir) && projects_dir.exists() {
            return Ok(HarnessDetection {
                harness: self.id(),
                display_name: self.display_name().to_string(),
                detected: true,
                data_dir: Some(projects_dir),
                details: None,
            });
        }
        if !env.is_tcc_protected(&db_path) && db_path.exists() {
            return Ok(HarnessDetection {
                harness: self.id(),
                display_name: self.display_name().to_string(),
                detected: true,
                data_dir: Some(workbuddy_dir),
                details: None,
            });
        }
        if !env.is_tcc_protected(&workbuddy_dir) && workbuddy_dir.exists() {
            return Ok(HarnessDetection {
                harness: self.id(),
                display_name: self.display_name().to_string(),
                detected: true,
                data_dir: Some(workbuddy_dir),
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
        let (workbuddy_dir, _, _, _) = self.resolve_dirs(&env);
        if env.is_tcc_protected(&workbuddy_dir) {
            return Ok(Vec::new());
        }

        let default_opts = ExportOptions {
            env: Some(env.clone()),
            include_tool_results: false,
            include_system_messages: false,
            include_native_mirror: false,
            include_full_transcript: false,
            since_step_index: None,
        };

        let db_rows = read_workbuddy_sessions_db(&env, &workbuddy_dir);
        let db_map: HashMap<String, WorkBuddySessionDbRow> =
            db_rows.into_iter().map(|r| (r.id.clone(), r)).collect();

        let file_map = self.find_all_transcript_files(&env);
        let mut summaries = Vec::new();

        for (stem_id, file_path) in file_map {
            let db_row = db_map.get(&stem_id);
            if db_row.is_some_and(|r| r.is_deleted) {
                continue;
            }
            let Ok(parsed) = parse_workbuddy_session_file(&file_path, &default_opts) else {
                continue;
            };
            if parsed.turns.is_empty() {
                continue;
            }
            let effective_db_row = db_row.or_else(|| db_map.get(&parsed.session_id));
            if effective_db_row.is_some_and(|r| r.is_deleted) {
                continue;
            }

            let project_path = effective_db_row
                .and_then(|r| r.cwd.clone())
                .or_else(|| parsed.cwd.clone());
            if let Some(ref target_proj) = filter.project_path {
                let Some(ref cand) = project_path else {
                    continue;
                };
                if !paths_match_project(&env, cand, target_proj) {
                    continue;
                }
            }

            let first_user_text = parsed
                .turns
                .iter()
                .find(|t| t.role == TurnRole::User)
                .map(|t| t.content.as_str());
            let title = derive_workbuddy_title(
                effective_db_row.and_then(|r| r.custom_title.as_deref()),
                effective_db_row.and_then(|r| r.title.as_deref()),
                parsed.ai_title.as_deref(),
                first_user_text,
                &parsed.session_id,
            );

            let mtime_iso = safe_stat_mtime_iso(&file_path);
            let updated_at = effective_db_row
                .map(|r| r.updated_at_iso.clone())
                .or(parsed.last_timestamp)
                .unwrap_or(mtime_iso);
            let updated_mtime_ms =
                parse_timestamp_ms(&updated_at).or_else(|| safe_stat_mtime_ms(&file_path));
            if let (Some(cutoff), Some(actual)) = (filter.modified_after_ms, updated_mtime_ms) {
                if actual < cutoff {
                    continue;
                }
            }

            let harness_project_id = effective_db_row
                .and_then(|r| r.space_id.as_deref())
                .filter(|s| *s != "-1" && !s.is_empty())
                .map(ToString::to_string);

            summaries.push(LiveSessionSummary {
                harness: self.id(),
                conversation_id: parsed.session_id,
                title,
                workspace_paths: project_path.iter().cloned().collect(),
                project_path,
                updated_at,
                updated_mtime_ms,
                step_count: Some(parsed.turns.len() as u64),
                status: effective_db_row.map(|r| r.status.clone()),
                harness_project_id,
                parent_conversation_id: None,
                has_transcript: true,
                has_native_store: effective_db_row.is_some(),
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
        let (workbuddy_dir, _, projects_dir, _) = self.resolve_dirs(&env);
        if env.is_tcc_protected(&workbuddy_dir) {
            return Err(AdapterError::TccProtectedPath {
                path: workbuddy_dir.display().to_string(),
            });
        }
        if env.is_tcc_protected(&projects_dir) {
            return Err(AdapterError::TccProtectedPath {
                path: projects_dir.display().to_string(),
            });
        }

        let file_map = self.find_all_transcript_files(&env);
        let mut matched_file = file_map.get(conversation_id).cloned();
        if matched_file.is_none() {
            for file_path in file_map.values() {
                if let Ok(cand) = parse_workbuddy_session_file(file_path, opts) {
                    if cand.session_id == conversation_id {
                        matched_file = Some(file_path.clone());
                        break;
                    }
                }
            }
        }

        let Some(matched_path) = matched_file else {
            return Err(AdapterError::ConversationNotFound {
                harness: self.id(),
                conversation_id: conversation_id.to_string(),
            });
        };

        let mut parsed = parse_workbuddy_session_file(&matched_path, opts)?;
        let db_rows = read_workbuddy_sessions_db(&env, &workbuddy_dir);
        let db_row = db_rows
            .into_iter()
            .find(|r| r.id == parsed.session_id || r.id == conversation_id);

        let mut models_set: BTreeSet<String> = parsed.models_used.into_iter().collect();
        if let Some(ref model) = db_row.as_ref().and_then(|r| r.model.clone()) {
            models_set.insert(model.clone());
            for turn in &mut parsed.turns {
                if turn.role == TurnRole::Assistant && turn.model.is_none() {
                    turn.model = Some(model.clone());
                }
            }
        }
        let models_used: Vec<String> = models_set.into_iter().collect();

        let project_path = db_row
            .as_ref()
            .and_then(|r| r.cwd.clone())
            .or(parsed.cwd);
        let first_user_text = parsed
            .turns
            .iter()
            .find(|t| t.role == TurnRole::User)
            .map(|t| t.content.as_str());
        let title = derive_workbuddy_title(
            db_row.as_ref().and_then(|r| r.custom_title.as_deref()),
            db_row.as_ref().and_then(|r| r.title.as_deref()),
            parsed.ai_title.as_deref(),
            first_user_text,
            &parsed.session_id,
        );

        let created_at = parsed
            .first_timestamp
            .or_else(|| db_row.as_ref().map(|r| r.created_at_iso.clone()))
            .unwrap_or_else(now_iso);
        let updated_at = db_row
            .as_ref()
            .map(|r| r.updated_at_iso.clone())
            .or(parsed.last_timestamp)
            .unwrap_or_else(|| safe_stat_mtime_iso(&matched_path));

        let turns = filter_turns_since_step(parsed.turns, opts.since_step_index);
        let context_md = synthesize_markdown_context(
            self.id(),
            &title,
            &parsed.session_id,
            project_path.as_deref(),
            &models_used,
            &turns,
        );

        let mut meta = Map::new();
        if !models_used.is_empty() {
            meta.insert("modelsUsed".into(), json!(models_used));
        }
        if let Some(ref mode) = db_row.as_ref().and_then(|r| r.mode.clone()) {
            meta.insert("workbuddyMode".into(), Value::String(mode.clone()));
        }
        let metadata = if meta.is_empty() {
            None
        } else {
            Some(Value::Object(meta))
        };

        Ok(ExportedSession {
            harness: self.id(),
            conversation_id: parsed.session_id,
            title,
            workspace_paths: project_path.iter().cloned().collect(),
            project_path,
            code_commit_sha: None,
            code_branch: None,
            tags: vec!["workbuddy".to_string()],
            created_at,
            updated_at,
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
        let env = self.effective_env(opts.env.as_ref());
        let mut effective_opts = opts.clone();
        effective_opts.env = Some(env.clone());

        let target_cwd = opts
            .target_project_path
            .as_deref()
            .map(|p| resolve_path_lexical(&env, p))
            .unwrap_or_else(|| env.home_dir.clone());
        let target_cwd_str = target_cwd.to_string_lossy().into_owned();
        let is_macos = env.is_macos;
        let launch_command = if is_macos {
            format!("open -a \"WorkBuddy\" {}", shell_quote_double(&target_cwd_str))
        } else {
            format!("workbuddy {}", shell_quote_double(&target_cwd_str))
        };

        if opts.mode == RestoreMode::Handoff || opts.dry_run {
            let cmd = launch_command.clone();
            return create_handoff_restore(
                self.id(),
                self.display_name(),
                snapshot,
                &effective_opts,
                Some(move |_hp: &Path, _cwd: &Path| cmd),
                None,
            );
        }

        let (workbuddy_dir, db_path, projects_dir, _) = self.resolve_dirs(&env);
        if env.is_tcc_protected(&workbuddy_dir) {
            return Err(AdapterError::TccProtectedPath {
                path: workbuddy_dir.display().to_string(),
            });
        }
        if env.is_tcc_protected(&projects_dir) {
            return Err(AdapterError::TccProtectedPath {
                path: projects_dir.display().to_string(),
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
            if snapshot.head.harness == HarnessId::Workbuddy {
                if let Some(cid) = candidate.filter(|c| is_valid_uuid(c)) {
                    cid.trim().to_string()
                } else {
                    Uuid::new_v4().to_string()
                }
            } else {
                Uuid::new_v4().to_string()
            }
        };

        let encoded_dir = projects_dir.join(encode_workbuddy_project_path(&env, &target_cwd));
        let target_file = encoded_dir.join(format!("{session_id}.jsonl"));

        if target_file.is_file() && !opts.force {
            return Err(AdapterError::RestoreFailed {
                harness: self.id(),
                message: format!(
                    "WorkBuddy session file already exists at \"{}\". Pass force to overwrite it safely.",
                    target_file.display()
                ),
            });
        }

        let backup_path = write_workbuddy_native_session(
            &workbuddy_dir,
            &target_file,
            &session_id,
            &target_cwd_str,
            snapshot,
        )?;

        let mut instr = vec![
            format!(
                "Restored native WorkBuddy session ({} turn(s)) into:",
                snapshot.turns.len()
            ),
            format!("  Transcript: {}", target_file.display()),
            format!("  SQLite DB:  {}", db_path.display()),
        ];
        if let Some(ref bp) = backup_path {
            instr.push(format!("  DB Backup:  {}", bp.display()));
        }
        instr.push(format!("Open workspace in WorkBuddy: {launch_command}"));

        Ok(RestoreResult {
            harness: self.id(),
            mode: RestoreMode::Native,
            conversation_id: Some(session_id),
            native_path: Some(target_file),
            backup_path,
            handoff_path: Some(handoff_bundle.handoff_path),
            launch_command: Some(launch_command),
            instructions: instr.join("\n"),
            warnings: Vec::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_workbuddy_usage_normalizes_openai_inclusive_cache_reads() {
        // Real WorkBuddy format: input_tokens (138468) includes cache_read_input_tokens (109056),
        // because 138468 + 223 == 138691 (total_tokens).
        let raw = json!({
            "input_tokens": 138468,
            "output_tokens": 223,
            "cache_read_input_tokens": 109056,
            "total_tokens": 138691
        });
        let usage = parse_workbuddy_usage(Some(&raw)).expect("parsed usage");
        assert_eq!(usage.input_tokens, Some(138468 - 109056));
        assert_eq!(usage.output_tokens, Some(223));
        assert_eq!(usage.cache_read_tokens, Some(109056));
        assert_eq!(usage.total_tokens, Some(138691));
    }

    #[test]
    fn parse_workbuddy_usage_preserves_anthropic_exclusive_and_supports_details_array() {
        // Already-exclusive format: 500 + 175 != 4775 -> do NOT subtract cache_read again.
        let exclusive = json!({
            "input_tokens": 500,
            "output_tokens": 175,
            "cache_read_input_tokens": 4100,
            "total_tokens": 4775
        });
        let parsed_excl = parse_workbuddy_usage(Some(&exclusive)).expect("exclusive usage");
        assert_eq!(parsed_excl.input_tokens, Some(500));
        assert_eq!(parsed_excl.cache_read_tokens, Some(4100));
        assert_eq!(parsed_excl.total_tokens, Some(4775));

        // providerData.usage array details fallback (no message.usage).
        let provider_raw = json!({
            "inputTokens": 30432,
            "outputTokens": 275,
            "totalTokens": 30707,
            "inputTokensDetails": [{ "cached_tokens": 11264 }]
        });
        let parsed_pd = parse_workbuddy_usage(Some(&provider_raw)).expect("provider usage");
        assert_eq!(parsed_pd.input_tokens, Some(30432 - 11264));
        assert_eq!(parsed_pd.output_tokens, Some(275));
        assert_eq!(parsed_pd.cache_read_tokens, Some(11264));
        assert_eq!(parsed_pd.total_tokens, Some(30707));
    }
}
