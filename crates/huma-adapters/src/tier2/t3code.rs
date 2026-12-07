//! Tier 2 Adapter #14: `t3code` (T3 Code).
//!
//! Features:
//! - Honors `T3CODE_STATE_DIR`, `T3CODE_HOME`, and `T3CODE_BASE_DIR` env overrides; defaults to `~/.t3`
//! - Strictly read-only WAL-safe SQLite snapshot reader (`statev2.sqlite` + legacy `state.sqlite`)
//!   that NEVER acquires write locks or interferes with T3 Code's single-owner server lock
//! - Dual-schema support with automatic deduplication merge (Orchestrator V2 preferred over V1):
//!   1. Orchestrator V2 (`orchestration_v2_projection_threads`, `orchestration_v2_projection_turn_items`,
//!      `orchestration_v2_projection_messages`, `orchestration_v2_projection_runs`,
//!      `orchestration_v2_projection_provider_sessions`, `projection_projects`)
//!   2. Legacy V1 (`projection_threads`, `projection_thread_messages`, `projection_thread_sessions`,
//!      `projection_projects`)
//! - Preserves canonical project `workspace_root`, worktree paths, git branches, provider/model
//!   metadata, chronological run-ordered turns, reasoning blocks, and structured tool calls
//! - Filters soft-deleted threads, empty system-generated `"New thread"` stubs, and subagent /
//!   side-chat / workflow / delegated threads (unless `include_subagents` is requested)
//! - Hermetic detection (`statev2.sqlite`, `state.sqlite`, `~/.t3/userdata`, `~/.t3/bin/t3`,
//!   `t3` / `t3code` CLI binary, and `T3 Code*.app` macOS bundles), portable `RestoreMode::Handoff`,
//!   and macOS TCC zero-syscall protection

use crate::error::{AdapterError, AdapterResult};
use crate::generic::handoff::create_handoff_restore;
use crate::generic::sqlite_driver::{
    is_safe_sql_ident, list_sqlite_columns, list_sqlite_tables, sql_value_to_json,
    with_readonly_sqlite_or_default,
};
use crate::generic::utils::{
    any_path_matches_project, derive_session_title, filter_turns_since_step, find_binary,
    find_mac_app, normalize_timestamp, parse_timestamp_ms, resolve_path_lexical,
    safe_stat_mtime_iso, safe_stat_mtime_ms, synthesize_markdown_context,
    truncate_with_char_count_suffix,
};
use crate::types::{
    AdapterEnv, ExportOptions, ExportedSession, ExportedTurn, HarnessAdapter, HarnessDetection,
    HydratedHeadSnapshot, ListFilter, LiveSessionSummary, RestoreOptions, RestoreResult,
};
use huma_core::ids::HarnessId;
use huma_core::model::{TokenUsage, ToolCall, TurnRole, TurnStatus, TurnType};
use rusqlite::Connection;
use serde_json::{json, Map, Value};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

const T3CODE_MACOS_APPS: &[&str] = &[
    "T3 Code.app",
    "T3 Code (Beta).app",
    "T3 Code (Alpha).app",
    "T3 Code (Dev).app",
];

#[derive(Debug, Clone, Default)]
pub struct T3CodeAdapter {
    pub t3code_home_override: Option<PathBuf>,
    pub default_env: Option<AdapterEnv>,
}

/// Alias matching canonical lowercase-c harness naming (`HarnessId::T3code`).
pub type T3codeAdapter = T3CodeAdapter;

impl T3CodeAdapter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_env(env: AdapterEnv) -> Self {
        Self {
            t3code_home_override: None,
            default_env: Some(env),
        }
    }

    pub fn with_dir(t3code_home: PathBuf) -> Self {
        Self {
            t3code_home_override: Some(t3code_home),
            default_env: None,
        }
    }

    fn effective_env(&self, override_env: Option<&AdapterEnv>) -> AdapterEnv {
        override_env
            .cloned()
            .or_else(|| self.default_env.clone())
            .unwrap_or_else(AdapterEnv::current)
    }

    /// Resolves candidate T3 Code root directories in priority order
    /// (`T3CODE_STATE_DIR` > `T3CODE_HOME` > `T3CODE_BASE_DIR`, defaulting to `~/.t3`).
    pub fn resolve_roots(&self, env: &AdapterEnv) -> Vec<PathBuf> {
        if let Some(ref custom) = self.t3code_home_override {
            return vec![custom.clone()];
        }
        let mut roots = Vec::new();
        for var in ["T3CODE_STATE_DIR", "T3CODE_HOME", "T3CODE_BASE_DIR"] {
            if let Some(env_dir) = env.env_var(var) {
                let resolved = resolve_path_lexical(env, env_dir);
                if !roots.contains(&resolved) {
                    roots.push(resolved);
                }
            }
        }
        if roots.is_empty() {
            roots.push(env.home_dir.join(".t3"));
        }
        roots
    }

    /// Resolves the primary T3 Code root directory (`T3CODE_STATE_DIR` > `T3CODE_HOME` > `T3CODE_BASE_DIR` > `~/.t3`).
    pub fn resolve_home(&self, env: &AdapterEnv) -> PathBuf {
        self.resolve_roots(env)
            .into_iter()
            .next()
            .unwrap_or_else(|| env.home_dir.join(".t3"))
    }

    /// Returns existing SQLite DB paths in priority order (`statev2.sqlite` before `state.sqlite`)
    /// plus an optional TCC-protected path if any configured root is blocked.
    fn list_state_dbs(&self, env: &AdapterEnv) -> (Vec<PathBuf>, Option<PathBuf>) {
        let mut dbs = Vec::new();
        let mut tcc_blocked: Option<PathBuf> = None;

        for root in self.resolve_roots(env) {
            if env.is_tcc_protected(&root) {
                tcc_blocked.get_or_insert(root);
                continue;
            }

            let candidates = [
                root.join("userdata").join("statev2.sqlite"),
                root.join("statev2.sqlite"),
                root.join("userdata").join("state.sqlite"),
                root.join("state.sqlite"),
            ];

            for cand in candidates {
                if env.is_tcc_protected(&cand) {
                    tcc_blocked.get_or_insert(cand);
                    continue;
                }
                if cand.is_file() && !dbs.contains(&cand) {
                    dbs.push(cand);
                }
            }
        }
        (dbs, tcc_blocked)
    }
}

// ---------------------------------------------------------------------------
// Internal SQLite Projection DTOs & Helpers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct T3ProjectMeta {
    workspace_root: Option<String>,
    title: Option<String>,
}

#[derive(Debug, Clone)]
struct T3RunMeta {
    ordinal: i64,
    provider: Option<String>,
    model: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct T3ProviderSessionMeta {
    cwd: Option<String>,
    model: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct T3ProviderTurnMeta {
    model: Option<String>,
    usage: Option<TokenUsage>,
}

#[derive(Debug, Clone)]
struct T3SummaryEntry {
    summary: LiveSessionSummary,
    schema_rank: u8,
    step_count: u64,
}

#[derive(Debug, Clone)]
struct T3ExportEntry {
    session: ExportedSession,
    schema_rank: u8,
}

fn pick_col(cols: &HashSet<String>, names: &[&str], alias: &str) -> String {
    for name in names {
        if is_safe_sql_ident(name) && cols.contains(*name) {
            return format!("{name} AS {alias}");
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

fn parse_json_obj(raw: Option<&str>) -> Option<Map<String, Value>> {
    let text = raw?.trim();
    if !text.starts_with('{') {
        return None;
    }
    match serde_json::from_str::<Value>(text).ok()? {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

fn str_field<'a>(obj: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    obj.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn format_provider_model(provider: Option<&str>, model: Option<&str>) -> Option<String> {
    let m = model.map(str::trim).filter(|s| !s.is_empty())?;
    if let Some(p) = provider.map(str::trim).filter(|s| !s.is_empty()) {
        if !m.contains('/') {
            return Some(format!("{p}/{m}"));
        }
    }
    Some(m.to_string())
}

fn extract_model_from_selection(
    selection: Option<&Value>,
    fallback_provider: Option<&str>,
) -> Option<String> {
    let obj = selection?.as_object()?;
    let provider = str_field(obj, "provider")
        .or_else(|| str_field(obj, "instanceId"))
        .or(fallback_provider);
    let model = str_field(obj, "model").or_else(|| str_field(obj, "modelId"));
    format_provider_model(provider, model)
}

fn is_placeholder_thread_title(title: &str) -> bool {
    let trimmed = title.trim();
    trimmed.is_empty() || trimmed.eq_ignore_ascii_case("new thread")
}

fn map_turn_status(raw: Option<&str>) -> TurnStatus {
    match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("failed" | "error") => TurnStatus::Error,
        Some("cancelled" | "canceled" | "aborted" | "interrupted") => TurnStatus::Cancelled,
        Some("running" | "in_progress" | "streaming" | "pending" | "queued") => {
            TurnStatus::InProgress
        }
        _ => TurnStatus::Completed,
    }
}

fn build_workspace_paths(
    worktree_path: Option<&str>,
    project_root: Option<&str>,
    fallback_cwd: Option<&str>,
) -> (Option<String>, Vec<String>) {
    let primary = worktree_path
        .or(project_root)
        .or(fallback_cwd)
        .map(ToString::to_string);
    let mut paths = Vec::new();
    for cand in [worktree_path, project_root, fallback_cwd]
        .into_iter()
        .flatten()
    {
        if !paths.iter().any(|existing: &String| existing == cand) {
            paths.push(cand.to_string());
        }
    }
    (primary, paths)
}

fn load_projects_map(conn: &Connection, tables: &HashSet<String>) -> HashMap<String, T3ProjectMeta> {
    let mut map = HashMap::new();
    if !tables.contains("projection_projects") {
        return map;
    }
    let cols = list_sqlite_columns(conn, "projection_projects");
    if !cols.contains("project_id") {
        return map;
    }
    let sql = format!(
        "SELECT project_id, {}, {} FROM projection_projects",
        pick_col(&cols, &["workspace_root", "path", "cwd"], "workspace_root"),
        pick_col(&cols, &["title", "name"], "title"),
    );
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return map;
    };
    let Ok(mut rows) = stmt.query([]) else {
        return map;
    };
    while let Ok(Some(row)) = rows.next() {
        let Some(pid) = json_opt_trimmed(row.get_ref(0).ok().map(sql_value_to_json)) else {
            continue;
        };
        let workspace_root = json_opt_trimmed(row.get_ref(1).ok().map(sql_value_to_json));
        let title = json_opt_trimmed(row.get_ref(2).ok().map(sql_value_to_json));
        map.insert(
            pid,
            T3ProjectMeta {
                workspace_root,
                title,
            },
        );
    }
    map
}

fn load_v2_provider_sessions(
    conn: &Connection,
    tables: &HashSet<String>,
) -> HashMap<String, T3ProviderSessionMeta> {
    let mut map = HashMap::new();
    if !tables.contains("orchestration_v2_projection_provider_sessions") {
        return map;
    }
    let cols = list_sqlite_columns(conn, "orchestration_v2_projection_provider_sessions");
    if !cols.contains("thread_id") {
        return map;
    }
    let order = if cols.contains("updated_at") {
        " ORDER BY updated_at DESC"
    } else {
        ""
    };
    let sql = format!(
        "SELECT thread_id, {}, {}, {}, {} FROM orchestration_v2_projection_provider_sessions \
         WHERE thread_id IS NOT NULL{order}",
        pick_col(&cols, &["provider"], "provider"),
        pick_col(&cols, &["driver"], "driver"),
        pick_col(&cols, &["model"], "model"),
        pick_col(&cols, &["payload_json"], "payload_json"),
    );
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return map;
    };
    let Ok(mut rows) = stmt.query([]) else {
        return map;
    };
    while let Ok(Some(row)) = rows.next() {
        let Some(tid) = json_opt_trimmed(row.get_ref(0).ok().map(sql_value_to_json)) else {
            continue;
        };
        if map.contains_key(&tid) {
            continue;
        }
        let provider_col = json_opt_trimmed(row.get_ref(1).ok().map(sql_value_to_json));
        let driver_col = json_opt_trimmed(row.get_ref(2).ok().map(sql_value_to_json));
        let model_col = json_opt_trimmed(row.get_ref(3).ok().map(sql_value_to_json));
        let payload_str = json_opt_trimmed(row.get_ref(4).ok().map(sql_value_to_json));
        let obj = parse_json_obj(payload_str.as_deref());

        let cwd = obj
            .as_ref()
            .and_then(|o| str_field(o, "cwd"))
            .map(ToString::to_string);
        let provider = obj
            .as_ref()
            .and_then(|o| str_field(o, "providerInstanceId").or_else(|| str_field(o, "driver")))
            .map(ToString::to_string)
            .or(provider_col)
            .or(driver_col);
        let raw_model = model_col.or_else(|| {
            obj.as_ref()
                .and_then(|o| str_field(o, "model").or_else(|| str_field(o, "modelId")))
                .map(ToString::to_string)
        });
        let model = format_provider_model(provider.as_deref(), raw_model.as_deref());

        if cwd.is_some() || model.is_some() {
            map.insert(tid, T3ProviderSessionMeta { cwd, model });
        }
    }
    map
}

fn parse_u64_json(val: Option<&Value>) -> Option<u64> {
    let v = val?;
    v.as_u64().or_else(|| {
        v.as_f64()
            .filter(|f| f.is_finite() && *f >= 0.0)
            .map(|f| f.floor() as u64)
    })
}

fn parse_v2_token_usage(raw: Option<&Value>) -> Option<TokenUsage> {
    let obj = raw?.as_object()?;
    let input_tokens = parse_u64_json(obj.get("inputTokens").or_else(|| obj.get("input_tokens")));
    let output_tokens =
        parse_u64_json(obj.get("outputTokens").or_else(|| obj.get("output_tokens")));
    let cache_read_tokens = parse_u64_json(
        obj.get("cachedInputTokens")
            .or_else(|| obj.get("cacheReadTokens"))
            .or_else(|| obj.get("cache_read_tokens")),
    );
    let total_tokens = parse_u64_json(obj.get("totalTokens").or_else(|| obj.get("total_tokens")))
        .or_else(|| {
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

fn load_v2_provider_turns_for_thread(
    conn: &Connection,
    tables: &HashSet<String>,
    thread_id: &str,
    fallback_provider: Option<&str>,
) -> HashMap<String, T3ProviderTurnMeta> {
    let mut map = HashMap::new();
    if !tables.contains("orchestration_v2_projection_provider_turns") {
        return map;
    }
    let cols = list_sqlite_columns(conn, "orchestration_v2_projection_provider_turns");
    if !cols.contains("provider_turn_id") || !cols.contains("thread_id") {
        return map;
    }
    let sql = format!(
        "SELECT provider_turn_id, {} FROM orchestration_v2_projection_provider_turns \
         WHERE thread_id = ?1",
        pick_col(&cols, &["payload_json"], "payload_json"),
    );
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return map;
    };
    let Ok(mut rows) = stmt.query([thread_id]) else {
        return map;
    };
    while let Ok(Some(row)) = rows.next() {
        let Some(pt_id) = json_opt_trimmed(row.get_ref(0).ok().map(sql_value_to_json)) else {
            continue;
        };
        let payload_str = json_opt_trimmed(row.get_ref(1).ok().map(sql_value_to_json));
        let Some(payload) = parse_json_obj(payload_str.as_deref()) else {
            continue;
        };
        let usage_val = payload
            .get("turnTokenUsage")
            .or_else(|| payload.get("tokenUsage"))
            .or_else(|| payload.get("usage"));
        let usage = parse_v2_token_usage(usage_val);

        let driver = payload
            .get("nativeTurnRef")
            .and_then(Value::as_object)
            .and_then(|r| str_field(r, "driver"))
            .or(fallback_provider);
        let raw_model = str_field(&payload, "model").or_else(|| {
            usage_val
                .and_then(Value::as_object)
                .and_then(|u| u.get("models"))
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        });
        let model = format_provider_model(driver, raw_model);

        if usage.is_some() || model.is_some() {
            map.insert(pt_id, T3ProviderTurnMeta { model, usage });
        }
    }
    map
}

fn load_grouped_counts(conn: &Connection, sql: &str) -> HashMap<String, u64> {
    let mut map = HashMap::new();
    let Ok(mut stmt) = conn.prepare(sql) else {
        return map;
    };
    let Ok(mut rows) = stmt.query([]) else {
        return map;
    };
    while let Ok(Some(row)) = rows.next() {
        let Some(id) = json_opt_trimmed(row.get_ref(0).ok().map(sql_value_to_json)) else {
            continue;
        };
        let count = row.get::<_, i64>(1).unwrap_or(0).max(0) as u64;
        map.insert(id, count);
    }
    map
}

fn extract_v2_lineage(
    payload: Option<&Map<String, Value>>,
    thread_id: &str,
) -> (Option<String>, bool) {
    let Some(obj) = payload else {
        return (None, false);
    };

    let lineage = obj.get("lineage").and_then(Value::as_object);
    let delegated = obj.get("delegatedFrom").and_then(Value::as_object);
    let handoff = obj.get("handoff").and_then(Value::as_object);

    let parent_id = lineage
        .and_then(|l| str_field(l, "parentThreadId"))
        .or_else(|| {
            delegated.and_then(|d| {
                str_field(d, "threadId")
                    .or_else(|| str_field(d, "parentThreadId"))
                    .or_else(|| str_field(d, "sourceThreadId"))
            })
        })
        .or_else(|| {
            handoff.and_then(|h| {
                str_field(h, "parentThreadId")
                    .or_else(|| str_field(h, "sourceThreadId"))
                    .or_else(|| str_field(h, "fromThreadId"))
            })
        })
        .filter(|pid| *pid != thread_id)
        .map(ToString::to_string);

    let is_subagent = lineage.is_some_and(|l| {
        str_field(l, "relationshipToParent") == Some("subagent")
            || l.get("sideChat").and_then(Value::as_bool) == Some(true)
            || l.get("sideChat").and_then(Value::as_i64) == Some(1)
            || l.get("workflowStep").and_then(Value::as_bool) == Some(true)
            || l.get("workflowStep").and_then(Value::as_i64) == Some(1)
    }) || delegated.is_some()
        || handoff.is_some_and(|h| str_field(h, "state") == Some("departed"));

    (parent_id, is_subagent)
}

fn extract_attachments_note(payload: &Map<String, Value>) -> Option<String> {
    let arr = payload.get("attachments").and_then(Value::as_array)?;
    if arr.is_empty() {
        return None;
    }
    let mut names = Vec::new();
    for item in arr {
        if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            names.push(s.to_string());
        } else if let Some(obj) = item.as_object() {
            if let Some(name) = str_field(obj, "name")
                .or_else(|| str_field(obj, "fileName"))
                .or_else(|| str_field(obj, "path"))
                .or_else(|| str_field(obj, "id"))
            {
                names.push(name.to_string());
            }
        }
    }
    if names.is_empty() {
        Some(format!("[Attached {} file(s)]", arr.len()))
    } else {
        Some(format!("[Attached files: {}]", names.join(", ")))
    }
}

// ---------------------------------------------------------------------------
// Lightweight Metadata Listing (V2 + V1)
// ---------------------------------------------------------------------------

fn list_v2_summaries(
    conn: &Connection,
    tables: &HashSet<String>,
    projects: &HashMap<String, T3ProjectMeta>,
    db_path: &Path,
    env: &AdapterEnv,
    filter: &ListFilter,
) -> Vec<T3SummaryEntry> {
    if !tables.contains("orchestration_v2_projection_threads") {
        return Vec::new();
    }
    let cols = list_sqlite_columns(conn, "orchestration_v2_projection_threads");
    if !cols.contains("thread_id") {
        return Vec::new();
    }

    let msg_counts = if tables.contains("orchestration_v2_projection_messages") {
        load_grouped_counts(
            conn,
            "SELECT thread_id, COUNT(*) FROM orchestration_v2_projection_messages GROUP BY thread_id",
        )
    } else {
        HashMap::new()
    };

    let item_msg_counts = if tables.contains("orchestration_v2_projection_turn_items") {
        load_grouped_counts(
            conn,
            "SELECT thread_id, COUNT(*) FROM orchestration_v2_projection_turn_items \
             WHERE type IN ('user_message', 'assistant_message') GROUP BY thread_id",
        )
    } else {
        HashMap::new()
    };

    let provider_sessions = load_v2_provider_sessions(conn, tables);
    let fallback_iso = safe_stat_mtime_iso(db_path);
    let db_mtime_ms = safe_stat_mtime_ms(db_path);

    let sql = format!(
        "SELECT thread_id, {}, {}, {}, {}, {}, {}, {} FROM orchestration_v2_projection_threads",
        pick_col(&cols, &["project_id"], "project_id"),
        pick_col(&cols, &["title"], "title"),
        pick_col(&cols, &["created_at"], "created_at"),
        pick_col(&cols, &["updated_at"], "updated_at"),
        pick_col(&cols, &["archived_at"], "archived_at"),
        pick_col(&cols, &["deleted_at"], "deleted_at"),
        pick_col(&cols, &["payload_json"], "payload_json"),
    );

    let Ok(mut stmt) = conn.prepare(&sql) else {
        return Vec::new();
    };
    let Ok(mut rows) = stmt.query([]) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    while let Ok(Some(row)) = rows.next() {
        let Some(thread_id) = json_opt_trimmed(row.get_ref(0).ok().map(sql_value_to_json)) else {
            continue;
        };
        let project_id = json_opt_trimmed(row.get_ref(1).ok().map(sql_value_to_json));
        let raw_title = json_opt_trimmed(row.get_ref(2).ok().map(sql_value_to_json));
        let created_val = row.get_ref(3).ok().map(sql_value_to_json);
        let updated_val = row.get_ref(4).ok().map(sql_value_to_json);
        let archived_at = json_opt_trimmed(row.get_ref(5).ok().map(sql_value_to_json));
        let deleted_at = json_opt_trimmed(row.get_ref(6).ok().map(sql_value_to_json));
        let payload_str = json_opt_trimmed(row.get_ref(7).ok().map(sql_value_to_json));

        if deleted_at.is_some() {
            continue;
        }

        let payload = parse_json_obj(payload_str.as_deref());
        if payload
            .as_ref()
            .and_then(|p| str_field(p, "deletedAt"))
            .is_some()
        {
            continue;
        }

        let (parent_id, is_subagent) = extract_v2_lineage(payload.as_ref(), &thread_id);
        if !filter.include_subagents && is_subagent {
            continue;
        }

        let step_count = msg_counts
            .get(&thread_id)
            .copied()
            .unwrap_or(0)
            .max(item_msg_counts.get(&thread_id).copied().unwrap_or(0));

        let created_by = payload.as_ref().and_then(|p| str_field(p, "createdBy"));
        if step_count == 0
            && (created_by == Some("system")
                || raw_title
                    .as_deref()
                    .is_none_or(is_placeholder_thread_title))
        {
            continue;
        }

        let project_root = project_id
            .as_deref()
            .and_then(|pid| projects.get(pid))
            .and_then(|p| p.workspace_root.as_deref());
        let worktree_path = payload.as_ref().and_then(|p| str_field(p, "worktreePath"));
        let session_cwd = provider_sessions
            .get(&thread_id)
            .and_then(|ps| ps.cwd.as_deref());
        let (project_path, workspace_paths) =
            build_workspace_paths(worktree_path, project_root, session_cwd);

        if let Some(ref target_proj) = filter.project_path {
            if workspace_paths.is_empty()
                || !any_path_matches_project(env, &workspace_paths, target_proj)
            {
                continue;
            }
        }

        let updated_at = updated_val
            .as_ref()
            .and_then(normalize_timestamp)
            .or_else(|| created_val.as_ref().and_then(normalize_timestamp))
            .unwrap_or_else(|| fallback_iso.clone());
        let updated_mtime_ms = parse_timestamp_ms(&updated_at).or(db_mtime_ms);

        if let (Some(cutoff), Some(actual)) = (filter.modified_after_ms, updated_mtime_ms) {
            if actual < cutoff {
                continue;
            }
        }

        let title_candidate = raw_title
            .as_deref()
            .filter(|t| !is_placeholder_thread_title(t));
        let title = derive_session_title(&[title_candidate], "T3 Code", &thread_id);

        out.push(T3SummaryEntry {
            summary: LiveSessionSummary {
                harness: HarnessId::T3code,
                conversation_id: thread_id,
                title,
                project_path,
                workspace_paths,
                updated_at,
                updated_mtime_ms,
                step_count: (step_count > 0).then_some(step_count),
                status: archived_at.map(|_| "archived".to_string()),
                harness_project_id: project_id,
                parent_conversation_id: parent_id,
                has_transcript: true,
                has_native_store: true,
            },
            schema_rank: 2,
            step_count,
        });
    }
    out
}

fn list_v1_summaries(
    conn: &Connection,
    tables: &HashSet<String>,
    projects: &HashMap<String, T3ProjectMeta>,
    db_path: &Path,
    env: &AdapterEnv,
    filter: &ListFilter,
) -> Vec<T3SummaryEntry> {
    if !tables.contains("projection_threads") {
        return Vec::new();
    }
    let cols = list_sqlite_columns(conn, "projection_threads");
    if !cols.contains("thread_id") {
        return Vec::new();
    }

    let msg_counts = if tables.contains("projection_thread_messages") {
        load_grouped_counts(
            conn,
            "SELECT thread_id, COUNT(*) FROM projection_thread_messages GROUP BY thread_id",
        )
    } else {
        HashMap::new()
    };

    let fallback_iso = safe_stat_mtime_iso(db_path);
    let db_mtime_ms = safe_stat_mtime_ms(db_path);

    let sql = format!(
        "SELECT thread_id, {}, {}, {}, {}, {}, {}, {} FROM projection_threads",
        pick_col(&cols, &["project_id"], "project_id"),
        pick_col(&cols, &["title"], "title"),
        pick_col(&cols, &["worktree_path"], "worktree_path"),
        pick_col(&cols, &["created_at"], "created_at"),
        pick_col(&cols, &["updated_at"], "updated_at"),
        pick_col(&cols, &["archived_at"], "archived_at"),
        pick_col(&cols, &["deleted_at"], "deleted_at"),
    );

    let Ok(mut stmt) = conn.prepare(&sql) else {
        return Vec::new();
    };
    let Ok(mut rows) = stmt.query([]) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    while let Ok(Some(row)) = rows.next() {
        let Some(thread_id) = json_opt_trimmed(row.get_ref(0).ok().map(sql_value_to_json)) else {
            continue;
        };
        let project_id = json_opt_trimmed(row.get_ref(1).ok().map(sql_value_to_json));
        let raw_title = json_opt_trimmed(row.get_ref(2).ok().map(sql_value_to_json));
        let worktree_path = json_opt_trimmed(row.get_ref(3).ok().map(sql_value_to_json));
        let created_val = row.get_ref(4).ok().map(sql_value_to_json);
        let updated_val = row.get_ref(5).ok().map(sql_value_to_json);
        let archived_at = json_opt_trimmed(row.get_ref(6).ok().map(sql_value_to_json));
        let deleted_at = json_opt_trimmed(row.get_ref(7).ok().map(sql_value_to_json));

        if deleted_at.is_some() {
            continue;
        }

        let step_count = msg_counts.get(&thread_id).copied().unwrap_or(0);
        if step_count == 0
            && raw_title
                .as_deref()
                .is_none_or(is_placeholder_thread_title)
        {
            continue;
        }

        let project_root = project_id
            .as_deref()
            .and_then(|pid| projects.get(pid))
            .and_then(|p| p.workspace_root.as_deref());
        let (project_path, workspace_paths) =
            build_workspace_paths(worktree_path.as_deref(), project_root, None);

        if let Some(ref target_proj) = filter.project_path {
            if workspace_paths.is_empty()
                || !any_path_matches_project(env, &workspace_paths, target_proj)
            {
                continue;
            }
        }

        let updated_at = updated_val
            .as_ref()
            .and_then(normalize_timestamp)
            .or_else(|| created_val.as_ref().and_then(normalize_timestamp))
            .unwrap_or_else(|| fallback_iso.clone());
        let updated_mtime_ms = parse_timestamp_ms(&updated_at).or(db_mtime_ms);

        if let (Some(cutoff), Some(actual)) = (filter.modified_after_ms, updated_mtime_ms) {
            if actual < cutoff {
                continue;
            }
        }

        let title_candidate = raw_title
            .as_deref()
            .filter(|t| !is_placeholder_thread_title(t));
        let title = derive_session_title(&[title_candidate], "T3 Code", &thread_id);

        out.push(T3SummaryEntry {
            summary: LiveSessionSummary {
                harness: HarnessId::T3code,
                conversation_id: thread_id,
                title,
                project_path,
                workspace_paths,
                updated_at,
                updated_mtime_ms,
                step_count: (step_count > 0).then_some(step_count),
                status: archived_at.map(|_| "archived".to_string()),
                harness_project_id: project_id,
                parent_conversation_id: None,
                has_transcript: true,
                has_native_store: true,
            },
            schema_rank: 1,
            step_count,
        });
    }
    out
}

// ---------------------------------------------------------------------------
// Full Session Export (V2 Orchestrator + V1 Legacy)
// ---------------------------------------------------------------------------

fn load_v2_runs_for_thread(
    conn: &Connection,
    tables: &HashSet<String>,
    thread_id: &str,
) -> HashMap<String, T3RunMeta> {
    let mut map = HashMap::new();
    if !tables.contains("orchestration_v2_projection_runs") {
        return map;
    }
    let cols = list_sqlite_columns(conn, "orchestration_v2_projection_runs");
    if !cols.contains("run_id") || !cols.contains("thread_id") {
        return map;
    }
    let sql = format!(
        "SELECT run_id, {}, {}, {} FROM orchestration_v2_projection_runs WHERE thread_id = ?1",
        pick_col(&cols, &["ordinal"], "ordinal"),
        pick_col(&cols, &["provider"], "provider"),
        pick_col(&cols, &["payload_json"], "payload_json"),
    );
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return map;
    };
    let Ok(mut rows) = stmt.query([thread_id]) else {
        return map;
    };
    while let Ok(Some(row)) = rows.next() {
        let Some(run_id) = json_opt_trimmed(row.get_ref(0).ok().map(sql_value_to_json)) else {
            continue;
        };
        let ordinal = row.get::<_, i64>(1).unwrap_or(0);
        let provider = json_opt_trimmed(row.get_ref(2).ok().map(sql_value_to_json));
        let payload_str = json_opt_trimmed(row.get_ref(3).ok().map(sql_value_to_json));
        let payload = parse_json_obj(payload_str.as_deref());
        let model = payload
            .as_ref()
            .and_then(|p| extract_model_from_selection(p.get("modelSelection"), provider.as_deref()))
            .or_else(|| {
                payload.as_ref().and_then(|p| {
                    format_provider_model(provider.as_deref(), str_field(p, "model"))
                })
            });
        map.insert(
            run_id,
            T3RunMeta {
                ordinal,
                provider,
                model,
            },
        );
    }
    map
}

fn resolve_v2_assistant_model(
    run_id: Option<&str>,
    provider_turn_id: Option<&str>,
    runs: &HashMap<String, T3RunMeta>,
    provider_turns: &HashMap<String, T3ProviderTurnMeta>,
    session_model: Option<&str>,
    default_model: Option<&str>,
) -> Option<String> {
    let run_meta = run_id.and_then(|rid| runs.get(rid));
    if let Some(m) = run_meta.and_then(|r| r.model.clone()) {
        return Some(m);
    }
    if let Some(pt_model) = provider_turn_id
        .and_then(|ptid| provider_turns.get(ptid))
        .and_then(|pt| pt.model.as_deref())
    {
        return format_provider_model(
            run_meta.and_then(|r| r.provider.as_deref()),
            Some(pt_model),
        );
    }
    session_model
        .map(ToString::to_string)
        .or_else(|| default_model.map(ToString::to_string))
}

fn summarize_tool_calls_label(tool_calls: &[ToolCall]) -> String {
    let mut unique: Vec<&str> = Vec::new();
    for tc in tool_calls {
        if !unique.contains(&tc.name.as_str()) {
            unique.push(tc.name.as_str());
        }
    }
    const MAX_SHOWN: usize = 5;
    if unique.len() <= MAX_SHOWN {
        format!("[Tool calls: {}]", unique.join(", "))
    } else {
        let extra = unique.len() - MAX_SHOWN;
        format!(
            "[Tool calls: {}, ... (+{extra} more)]",
            unique[..MAX_SHOWN].join(", ")
        )
    }
}

fn build_turn_metadata(
    run_id: Option<&str>,
    provider_turn_id: Option<&str>,
) -> Option<Value> {
    if run_id.is_none() && provider_turn_id.is_none() {
        return None;
    }
    let mut m = Map::new();
    if let Some(rid) = run_id {
        m.insert("runId".to_string(), Value::String(rid.to_string()));
    }
    if let Some(ptid) = provider_turn_id {
        m.insert(
            "providerTurnId".to_string(),
            Value::String(ptid.to_string()),
        );
    }
    Some(Value::Object(m))
}

#[derive(Default)]
struct PendingAssistantAcc {
    run_id: Option<String>,
    provider_turn_id: Option<String>,
    thinking: Vec<String>,
    tool_calls: Vec<ToolCall>,
    started_at: Option<String>,
    status: TurnStatus,
}

impl PendingAssistantAcc {
    fn is_empty(&self) -> bool {
        self.thinking.is_empty() && self.tool_calls.is_empty()
    }

    #[allow(clippy::too_many_arguments)]
    fn flush_into(
        &mut self,
        turns: &mut Vec<ExportedTurn>,
        turn_provider_turn_ids: &mut Vec<Option<String>>,
        runs: &HashMap<String, T3RunMeta>,
        provider_turns: &HashMap<String, T3ProviderTurnMeta>,
        session_model: Option<&str>,
        default_model: Option<&str>,
        models_used: &mut BTreeSet<String>,
        fallback_ts: &str,
    ) {
        if self.is_empty() {
            self.run_id = None;
            self.provider_turn_id = None;
            self.started_at = None;
            self.status = TurnStatus::Completed;
            return;
        }
        let thinking = if self.thinking.is_empty() {
            None
        } else {
            Some(self.thinking.join("\n\n"))
        };
        let tool_calls = std::mem::take(&mut self.tool_calls);
        self.thinking.clear();
        let run_id = self.run_id.take();
        let provider_turn_id = self.provider_turn_id.take();
        let created_at = self
            .started_at
            .take()
            .unwrap_or_else(|| fallback_ts.to_string());
        let status = self.status;
        self.status = TurnStatus::Completed;

        let model = resolve_v2_assistant_model(
            run_id.as_deref(),
            provider_turn_id.as_deref(),
            runs,
            provider_turns,
            session_model,
            default_model,
        );
        if let Some(ref m) = model {
            models_used.insert(m.clone());
        }

        let (turn_type, content) = if !tool_calls.is_empty() {
            (TurnType::ToolCall, summarize_tool_calls_label(&tool_calls))
        } else {
            (TurnType::Message, "[Thinking]".to_string())
        };

        let metadata = build_turn_metadata(run_id.as_deref(), provider_turn_id.as_deref());
        turn_provider_turn_ids.push(provider_turn_id);
        turns.push(ExportedTurn {
            step_index: None,
            role: TurnRole::Assistant,
            turn_type,
            content,
            thinking,
            tool_calls,
            model,
            status,
            usage: None,
            code_provenance: None,
            created_at,
            native_turn_id: None,
            native_parent_turn_id: None,
            metadata,
        });
    }
}

fn is_internal_workspace_prep_item(item_id: &str, payload: &Map<String, Value>) -> bool {
    item_id.contains("workspace-preparation")
        && payload
            .get("nativeItemRef")
            .is_none_or(Value::is_null)
}

fn build_tool_call_from_v2_item(
    item_id: &str,
    item_type: &str,
    status: &str,
    payload: &Map<String, Value>,
    include_tool_results: bool,
) -> ToolCall {
    let call_id = payload
        .get("nativeItemRef")
        .and_then(Value::as_object)
        .and_then(|r| str_field(r, "nativeId"))
        .map(ToString::to_string)
        .or_else(|| Some(item_id.to_string()));

    let name = str_field(payload, "toolName")
        .or_else(|| str_field(payload, "name"))
        .unwrap_or(item_type)
        .to_string();

    let arguments = match item_type {
        "command_execution" => payload
            .get("input")
            .or_else(|| payload.get("command"))
            .filter(|v| !v.is_null())
            .map(|v| {
                if let Some(cmd) = v.as_str() {
                    json!({ "command": cmd })
                } else {
                    v.clone()
                }
            }),
        "file_search" => {
            let mut m = Map::new();
            if let Some(pat) = str_field(payload, "pattern") {
                m.insert("pattern".to_string(), Value::String(pat.to_string()));
            }
            if let Some(path) = str_field(payload, "path") {
                m.insert("path".to_string(), Value::String(path.to_string()));
            }
            if m.is_empty() {
                payload.get("input").filter(|v| !v.is_null()).cloned()
            } else {
                Some(Value::Object(m))
            }
        }
        "file_change" | "file_edit" => payload
            .get("input")
            .or_else(|| payload.get("arguments"))
            .or_else(|| payload.get("args"))
            .filter(|v| !v.is_null())
            .cloned()
            .or_else(|| {
                let mut m = Map::new();
                if let Some(f) = str_field(payload, "fileName").or_else(|| str_field(payload, "path")) {
                    m.insert("fileName".to_string(), Value::String(f.to_string()));
                }
                if let Some(files) = payload.get("files").filter(|v| !v.is_null()) {
                    m.insert("files".to_string(), files.clone());
                }
                if let Some(changes) = payload.get("changes").filter(|v| !v.is_null()) {
                    m.insert("changes".to_string(), changes.clone());
                }
                if m.is_empty() {
                    None
                } else {
                    Some(Value::Object(m))
                }
            }),
        "web_search" => payload
            .get("input")
            .or_else(|| payload.get("arguments"))
            .filter(|v| !v.is_null())
            .cloned()
            .or_else(|| {
                let mut m = Map::new();
                if let Some(q) = str_field(payload, "query").or_else(|| str_field(payload, "pattern")) {
                    m.insert("query".to_string(), Value::String(q.to_string()));
                }
                if let Some(u) = str_field(payload, "url") {
                    m.insert("url".to_string(), Value::String(u.to_string()));
                }
                if m.is_empty() {
                    None
                } else {
                    Some(Value::Object(m))
                }
            }),
        _ => payload
            .get("input")
            .or_else(|| payload.get("arguments"))
            .or_else(|| payload.get("args"))
            .or_else(|| payload.get("fileName"))
            .or_else(|| payload.get("path"))
            .filter(|v| !v.is_null())
            .cloned(),
    };

    let raw_output = payload
        .get("output")
        .or_else(|| payload.get("result"))
        .or_else(|| payload.get("results"))
        .filter(|v| !v.is_null())
        .cloned();

    let output = if include_tool_results {
        match raw_output.as_ref() {
            Some(Value::String(s)) => Some(Value::String(truncate_with_char_count_suffix(s, 16_000))),
            Some(other) => Some(other.clone()),
            None => None,
        }
    } else {
        None
    };

    let exit_code = payload.get("exitCode").and_then(Value::as_i64);
    let is_failed = status.eq_ignore_ascii_case("failed")
        || status.eq_ignore_ascii_case("error")
        || exit_code.is_some_and(|code| code != 0);

    let error = str_field(payload, "error")
        .map(ToString::to_string)
        .or_else(|| {
            if !is_failed {
                return None;
            }
            if let Some(code) = exit_code.filter(|&c| c != 0) {
                return Some(format!("Command exited with code {code}"));
            }
            if let Some(Value::String(s)) = raw_output.as_ref() {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.chars().take(400).collect());
                }
            }
            if let Some(Value::Array(items)) = raw_output.as_ref() {
                for item in items {
                    if let Some(preview) = item
                        .as_object()
                        .and_then(|o| str_field(o, "preview").or_else(|| str_field(o, "error")))
                    {
                        return Some(preview.chars().take(400).collect());
                    }
                }
            }
            Some(format!("{name} failed"))
        });

    ToolCall {
        id: call_id,
        name,
        arguments,
        output,
        error,
    }
}

fn export_v2_thread(
    conn: &Connection,
    tables: &HashSet<String>,
    projects: &HashMap<String, T3ProjectMeta>,
    db_path: &Path,
    conversation_id: &str,
    opts: &ExportOptions,
) -> Option<T3ExportEntry> {
    if !tables.contains("orchestration_v2_projection_threads") {
        return None;
    }
    let t_cols = list_sqlite_columns(conn, "orchestration_v2_projection_threads");
    if !t_cols.contains("thread_id") {
        return None;
    }

    let t_sql = format!(
        "SELECT thread_id, {}, {}, {}, {}, {}, {}, {} \
         FROM orchestration_v2_projection_threads WHERE thread_id = ?1 LIMIT 1",
        pick_col(&t_cols, &["project_id"], "project_id"),
        pick_col(&t_cols, &["title"], "title"),
        pick_col(&t_cols, &["default_provider"], "default_provider"),
        pick_col(&t_cols, &["created_at"], "created_at"),
        pick_col(&t_cols, &["updated_at"], "updated_at"),
        pick_col(&t_cols, &["deleted_at"], "deleted_at"),
        pick_col(&t_cols, &["payload_json"], "payload_json"),
    );

    let mut stmt = conn.prepare(&t_sql).ok()?;
    let mut rows = stmt.query([conversation_id]).ok()?;
    let row = rows.next().ok()??;

    let thread_id = json_opt_trimmed(row.get_ref(0).ok().map(sql_value_to_json))?;
    let project_id = json_opt_trimmed(row.get_ref(1).ok().map(sql_value_to_json));
    let raw_title = json_opt_trimmed(row.get_ref(2).ok().map(sql_value_to_json));
    let default_provider = json_opt_trimmed(row.get_ref(3).ok().map(sql_value_to_json));
    let created_val = row.get_ref(4).ok().map(sql_value_to_json);
    let updated_val = row.get_ref(5).ok().map(sql_value_to_json);
    let deleted_at = json_opt_trimmed(row.get_ref(6).ok().map(sql_value_to_json));
    let payload_str = json_opt_trimmed(row.get_ref(7).ok().map(sql_value_to_json));

    if deleted_at.is_some() {
        return None;
    }

    let payload = parse_json_obj(payload_str.as_deref());
    if payload
        .as_ref()
        .and_then(|p| str_field(p, "deletedAt"))
        .is_some()
    {
        return None;
    }

    let fallback_iso = safe_stat_mtime_iso(db_path);
    let thread_created_at = created_val
        .as_ref()
        .and_then(normalize_timestamp)
        .unwrap_or_else(|| fallback_iso.clone());
    let thread_updated_at = updated_val
        .as_ref()
        .and_then(normalize_timestamp)
        .unwrap_or_else(|| thread_created_at.clone());

    let branch = payload
        .as_ref()
        .and_then(|p| str_field(p, "branch"))
        .map(ToString::to_string);
    let worktree_path = payload
        .as_ref()
        .and_then(|p| str_field(p, "worktreePath"))
        .map(ToString::to_string);
    let default_model = payload
        .as_ref()
        .and_then(|p| {
            extract_model_from_selection(p.get("modelSelection"), default_provider.as_deref())
        });

    let project_meta = project_id.as_deref().and_then(|pid| projects.get(pid));
    let provider_sessions = load_v2_provider_sessions(conn, tables);
    let session_meta = provider_sessions.get(&thread_id);
    let session_model = session_meta.and_then(|s| s.model.as_deref());
    let (project_path, workspace_paths) = build_workspace_paths(
        worktree_path.as_deref(),
        project_meta.and_then(|p| p.workspace_root.as_deref()),
        session_meta.and_then(|s| s.cwd.as_deref()),
    );

    let runs = load_v2_runs_for_thread(conn, tables, &thread_id);
    let provider_turns =
        load_v2_provider_turns_for_thread(conn, tables, &thread_id, default_provider.as_deref());

    let mut turns: Vec<ExportedTurn> = Vec::new();
    let mut turn_provider_turn_ids: Vec<Option<String>> = Vec::new();
    let mut models_used: BTreeSet<String> = BTreeSet::new();
    let mut first_user_text: Option<String> = None;
    let mut seen_message_ids: HashSet<String> = HashSet::new();

    // 1. Primary path: chronological `orchestration_v2_projection_turn_items` ordered by `ordinal ASC`
    if tables.contains("orchestration_v2_projection_turn_items") {
        let i_cols = list_sqlite_columns(conn, "orchestration_v2_projection_turn_items");
        if i_cols.contains("thread_id") && i_cols.contains("payload_json") {
            let order_clause = if i_cols.contains("ordinal") {
                "ORDER BY ordinal ASC, rowid ASC"
            } else {
                "ORDER BY rowid ASC"
            };
            let i_sql = format!(
                "SELECT {}, {}, {}, {}, {}, {}, {} FROM orchestration_v2_projection_turn_items \
                 WHERE thread_id = ?1 {order_clause}",
                pick_col(&i_cols, &["turn_item_id", "id"], "turn_item_id"),
                pick_col(&i_cols, &["run_id"], "run_id"),
                pick_col(&i_cols, &["provider_turn_id"], "provider_turn_id"),
                pick_col(&i_cols, &["type"], "item_type"),
                pick_col(&i_cols, &["status"], "status"),
                pick_col(&i_cols, &["updated_at"], "updated_at"),
                pick_col(&i_cols, &["payload_json"], "payload_json"),
            );

            if let Ok(mut i_stmt) = conn.prepare(&i_sql) {
                if let Ok(mut i_rows) = i_stmt.query([&thread_id]) {
                    let mut pending = PendingAssistantAcc::default();

                    while let Ok(Some(i_row)) = i_rows.next() {
                        let item_id =
                            json_opt_trimmed(i_row.get_ref(0).ok().map(sql_value_to_json))
                                .unwrap_or_default();
                        let run_id =
                            json_opt_trimmed(i_row.get_ref(1).ok().map(sql_value_to_json));
                        let provider_turn_id =
                            json_opt_trimmed(i_row.get_ref(2).ok().map(sql_value_to_json));
                        let item_type =
                            json_opt_trimmed(i_row.get_ref(3).ok().map(sql_value_to_json))
                                .unwrap_or_default();
                        let status_str =
                            json_opt_trimmed(i_row.get_ref(4).ok().map(sql_value_to_json))
                                .unwrap_or_else(|| "completed".to_string());
                        let row_updated = i_row.get_ref(5).ok().map(sql_value_to_json);
                        let item_payload_str =
                            json_opt_trimmed(i_row.get_ref(6).ok().map(sql_value_to_json));
                        let item_payload =
                            parse_json_obj(item_payload_str.as_deref()).unwrap_or_default();
                        let effective_provider_turn_id = provider_turn_id.or_else(|| {
                            str_field(&item_payload, "providerTurnId").map(ToString::to_string)
                        });

                        let item_ts = item_payload
                            .get("startedAt")
                            .and_then(normalize_timestamp)
                            .or_else(|| item_payload.get("completedAt").and_then(normalize_timestamp))
                            .or_else(|| item_payload.get("updatedAt").and_then(normalize_timestamp))
                            .or_else(|| row_updated.as_ref().and_then(normalize_timestamp))
                            .unwrap_or_else(|| thread_updated_at.clone());

                        match item_type.as_str() {
                            "user_message" => {
                                pending.flush_into(
                                    &mut turns,
                                    &mut turn_provider_turn_ids,
                                    &runs,
                                    &provider_turns,
                                    session_model,
                                    default_model.as_deref(),
                                    &mut models_used,
                                    &item_ts,
                                );

                                let msg_id = str_field(&item_payload, "messageId")
                                    .or_else(|| item_id.strip_prefix("turn-item:message:"))
                                    .filter(|s| !s.is_empty())
                                    .map(ToString::to_string);
                                if let Some(ref mid) = msg_id {
                                    seen_message_ids.insert(mid.clone());
                                }

                                let raw_text = item_payload
                                    .get("text")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .unwrap_or("");
                                let content = if !raw_text.is_empty() {
                                    raw_text.to_string()
                                } else if let Some(att_note) =
                                    extract_attachments_note(&item_payload)
                                {
                                    att_note
                                } else {
                                    continue;
                                };

                                if first_user_text.is_none() {
                                    first_user_text = Some(content.clone());
                                }

                                turn_provider_turn_ids.push(None);
                                turns.push(ExportedTurn {
                                    step_index: None,
                                    role: TurnRole::User,
                                    turn_type: TurnType::Message,
                                    content,
                                    thinking: None,
                                    tool_calls: Vec::new(),
                                    model: None,
                                    status: map_turn_status(Some(&status_str)),
                                    usage: None,
                                    code_provenance: None,
                                    created_at: item_ts,
                                    native_turn_id: msg_id.or_else(|| {
                                        (!item_id.is_empty()).then_some(item_id.clone())
                                    }),
                                    native_parent_turn_id: None,
                                    metadata: build_turn_metadata(run_id.as_deref(), None),
                                });
                            }
                            "reasoning" => {
                                if !pending.is_empty() && pending.run_id != run_id {
                                    pending.flush_into(
                                        &mut turns,
                                        &mut turn_provider_turn_ids,
                                        &runs,
                                        &provider_turns,
                                        session_model,
                                        default_model.as_deref(),
                                        &mut models_used,
                                        &item_ts,
                                    );
                                }
                                if let Some(text) = str_field(&item_payload, "text") {
                                    if pending.started_at.is_none() {
                                        pending.started_at = Some(item_ts);
                                    }
                                    pending.run_id = run_id;
                                    if effective_provider_turn_id.is_some() {
                                        pending.provider_turn_id = effective_provider_turn_id;
                                    }
                                    pending.thinking.push(text.to_string());
                                }
                            }
                            "assistant_message" => {
                                if !pending.is_empty() && pending.run_id != run_id {
                                    pending.flush_into(
                                        &mut turns,
                                        &mut turn_provider_turn_ids,
                                        &runs,
                                        &provider_turns,
                                        session_model,
                                        default_model.as_deref(),
                                        &mut models_used,
                                        &item_ts,
                                    );
                                }

                                let msg_id = str_field(&item_payload, "messageId")
                                    .or_else(|| item_id.strip_prefix("turn-item:message:"))
                                    .filter(|s| !s.is_empty())
                                    .map(ToString::to_string);
                                if let Some(ref mid) = msg_id {
                                    seen_message_ids.insert(mid.clone());
                                }

                                let raw_content = item_payload
                                    .get("text")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .unwrap_or("")
                                    .to_string();

                                let thinking = if pending.thinking.is_empty() {
                                    None
                                } else {
                                    Some(pending.thinking.join("\n\n"))
                                };
                                let tool_calls = std::mem::take(&mut pending.tool_calls);
                                let pending_pt_id = pending.provider_turn_id.take();
                                pending.thinking.clear();
                                pending.run_id = None;
                                pending.started_at = None;
                                pending.status = TurnStatus::Completed;

                                if raw_content.is_empty()
                                    && thinking.is_none()
                                    && tool_calls.is_empty()
                                {
                                    continue;
                                }

                                let pt_id = effective_provider_turn_id.or(pending_pt_id);
                                let model = resolve_v2_assistant_model(
                                    run_id.as_deref(),
                                    pt_id.as_deref(),
                                    &runs,
                                    &provider_turns,
                                    session_model,
                                    default_model.as_deref(),
                                );
                                if let Some(ref m) = model {
                                    models_used.insert(m.clone());
                                }

                                let (turn_type, content) = if !raw_content.is_empty() {
                                    (TurnType::Message, raw_content)
                                } else if !tool_calls.is_empty() {
                                    (TurnType::ToolCall, summarize_tool_calls_label(&tool_calls))
                                } else {
                                    (TurnType::Message, "[Thinking]".to_string())
                                };

                                let metadata =
                                    build_turn_metadata(run_id.as_deref(), pt_id.as_deref());
                                turn_provider_turn_ids.push(pt_id);
                                turns.push(ExportedTurn {
                                    step_index: None,
                                    role: TurnRole::Assistant,
                                    turn_type,
                                    content,
                                    thinking,
                                    tool_calls,
                                    model,
                                    status: map_turn_status(Some(&status_str)),
                                    usage: None,
                                    code_provenance: None,
                                    created_at: item_ts,
                                    native_turn_id: msg_id.or_else(|| {
                                        (!item_id.is_empty()).then_some(item_id.clone())
                                    }),
                                    native_parent_turn_id: None,
                                    metadata,
                                });
                            }
                            "system_notice" => {
                                if !opts.include_system_messages {
                                    continue;
                                }
                                let title = str_field(&item_payload, "title");
                                let msg = str_field(&item_payload, "message")
                                    .or_else(|| str_field(&item_payload, "text"));
                                let content = match (title, msg) {
                                    (Some(t), Some(m)) => format!("{t}: {m}"),
                                    (Some(t), None) => t.to_string(),
                                    (None, Some(m)) => m.to_string(),
                                    (None, None) => continue,
                                };
                                turn_provider_turn_ids.push(None);
                                turns.push(ExportedTurn {
                                    step_index: None,
                                    role: TurnRole::System,
                                    turn_type: TurnType::SystemEvent,
                                    content,
                                    thinking: None,
                                    tool_calls: Vec::new(),
                                    model: None,
                                    status: map_turn_status(Some(&status_str)),
                                    usage: None,
                                    code_provenance: None,
                                    created_at: item_ts,
                                    native_turn_id: (!item_id.is_empty()).then_some(item_id),
                                    native_parent_turn_id: None,
                                    metadata: build_turn_metadata(run_id.as_deref(), None),
                                });
                            }
                            "run_interrupt_result" => {
                                if !pending.is_empty() && pending.run_id == run_id {
                                    let mapped = map_turn_status(Some(&status_str));
                                    pending.status = if mapped == TurnStatus::Completed {
                                        TurnStatus::Cancelled
                                    } else {
                                        mapped
                                    };
                                }
                            }
                            "checkpoint" => {
                                // Internal git diff checkpoint marker — non-conversational.
                            }
                            "command_execution"
                            | "dynamic_tool"
                            | "file_search"
                            | "file_change"
                            | "file_edit"
                            | "mcp_tool_call"
                            | "web_search"
                            | "tool_call"
                            | "collab_tool_call"
                            | "subagent" => {
                                if is_internal_workspace_prep_item(&item_id, &item_payload) {
                                    continue;
                                }
                                if !pending.is_empty() && pending.run_id != run_id {
                                    pending.flush_into(
                                        &mut turns,
                                        &mut turn_provider_turn_ids,
                                        &runs,
                                        &provider_turns,
                                        session_model,
                                        default_model.as_deref(),
                                        &mut models_used,
                                        &item_ts,
                                    );
                                }
                                if pending.started_at.is_none() {
                                    pending.started_at = Some(item_ts);
                                }
                                pending.run_id = run_id;
                                if effective_provider_turn_id.is_some() {
                                    pending.provider_turn_id = effective_provider_turn_id;
                                }
                                let item_status = map_turn_status(Some(&status_str));
                                if item_status != TurnStatus::Completed {
                                    pending.status = item_status;
                                }
                                pending.tool_calls.push(build_tool_call_from_v2_item(
                                    &item_id,
                                    &item_type,
                                    &status_str,
                                    &item_payload,
                                    opts.include_tool_results,
                                ));
                            }
                            _ => {}
                        }
                    }

                    pending.flush_into(
                        &mut turns,
                        &mut turn_provider_turn_ids,
                        &runs,
                        &provider_turns,
                        session_model,
                        default_model.as_deref(),
                        &mut models_used,
                        &thread_updated_at,
                    );
                }
            }
        }
    }

    // Attach each `provider_turn_id`'s `TokenUsage` at most once to the final assistant turn
    // belonging to that provider turn (never double-counting multi-segment interrupted turns).
    if !provider_turns.is_empty() {
        let mut attached_turn_ids: HashSet<String> = HashSet::new();
        for (turn, pt_opt) in turns.iter_mut().zip(turn_provider_turn_ids.iter()).rev() {
            if turn.role != TurnRole::Assistant || turn.usage.is_some() {
                continue;
            }
            let Some(pt_id) = pt_opt.as_deref() else {
                continue;
            };
            if attached_turn_ids.contains(pt_id) {
                continue;
            }
            if let Some(usage) = provider_turns.get(pt_id).and_then(|pt| pt.usage.clone()) {
                turn.usage = Some(usage);
                attached_turn_ids.insert(pt_id.to_string());
            }
        }
    }

    // 2. Fallback / supplement from `orchestration_v2_projection_messages` for any messages
    //    not already represented in `turn_items` (e.g., messages-only DB or queued messages).
    if tables.contains("orchestration_v2_projection_messages") {
        let m_cols = list_sqlite_columns(conn, "orchestration_v2_projection_messages");
        if m_cols.contains("thread_id") && m_cols.contains("payload_json") {
            let m_order = if m_cols.contains("created_at") {
                "ORDER BY created_at ASC, rowid ASC"
            } else {
                "ORDER BY rowid ASC"
            };
            let m_sql = format!(
                "SELECT {}, {}, {}, {}, {}, rowid FROM orchestration_v2_projection_messages \
                 WHERE thread_id = ?1 {m_order}",
                pick_col(&m_cols, &["message_id", "id"], "message_id"),
                pick_col(&m_cols, &["run_id"], "run_id"),
                pick_col(&m_cols, &["role"], "role"),
                pick_col(&m_cols, &["created_at"], "created_at"),
                pick_col(&m_cols, &["payload_json"], "payload_json"),
            );
            if let Ok(mut m_stmt) = conn.prepare(&m_sql) {
                if let Ok(mut m_rows) = m_stmt.query([&thread_id]) {
                    let mut extra_msgs: Vec<(i64, u8, String, i64, ExportedTurn)> = Vec::new();
                    while let Ok(Some(m_row)) = m_rows.next() {
                        let msg_id =
                            json_opt_trimmed(m_row.get_ref(0).ok().map(sql_value_to_json))
                                .unwrap_or_default();
                        if !msg_id.is_empty() && seen_message_ids.contains(&msg_id) {
                            continue;
                        }
                        let run_id =
                            json_opt_trimmed(m_row.get_ref(1).ok().map(sql_value_to_json));
                        let role_str =
                            json_opt_trimmed(m_row.get_ref(2).ok().map(sql_value_to_json))
                                .unwrap_or_default();
                        let created_v = m_row.get_ref(3).ok().map(sql_value_to_json);
                        let payload_s =
                            json_opt_trimmed(m_row.get_ref(4).ok().map(sql_value_to_json));
                        let rowid = m_row.get::<_, i64>(5).unwrap_or(0);
                        let msg_payload = parse_json_obj(payload_s.as_deref()).unwrap_or_default();

                        let (role, role_rank) = match role_str.to_ascii_lowercase().as_str() {
                            "user" => (TurnRole::User, 0u8),
                            "assistant" => (TurnRole::Assistant, 1u8),
                            "system" => {
                                if !opts.include_system_messages {
                                    continue;
                                }
                                (TurnRole::System, 2u8)
                            }
                            _ => continue,
                        };

                        let raw_text = msg_payload
                            .get("text")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .unwrap_or("");
                        let content = if !raw_text.is_empty() {
                            raw_text.to_string()
                        } else if let Some(att_note) = extract_attachments_note(&msg_payload) {
                            att_note
                        } else {
                            continue;
                        };

                        if role == TurnRole::User && first_user_text.is_none() {
                            first_user_text = Some(content.clone());
                        }

                        let model = if role == TurnRole::Assistant {
                            let resolved = resolve_v2_assistant_model(
                                run_id.as_deref(),
                                None,
                                &runs,
                                &provider_turns,
                                session_model,
                                default_model.as_deref(),
                            );
                            if let Some(ref m) = resolved {
                                models_used.insert(m.clone());
                            }
                            resolved
                        } else {
                            None
                        };

                        let ts = created_v
                            .as_ref()
                            .and_then(normalize_timestamp)
                            .or_else(|| msg_payload.get("createdAt").and_then(normalize_timestamp))
                            .unwrap_or_else(|| thread_updated_at.clone());
                        let run_ordinal = run_id
                            .as_deref()
                            .and_then(|rid| runs.get(rid))
                            .map(|r| r.ordinal)
                            .unwrap_or(i64::MAX);

                        extra_msgs.push((
                            run_ordinal,
                            role_rank,
                            ts.clone(),
                            rowid,
                            ExportedTurn {
                                step_index: None,
                                role,
                                turn_type: if role == TurnRole::System {
                                    TurnType::SystemEvent
                                } else {
                                    TurnType::Message
                                },
                                content,
                                thinking: None,
                                tool_calls: Vec::new(),
                                model,
                                status: TurnStatus::Completed,
                                usage: None,
                                code_provenance: None,
                                created_at: ts,
                                native_turn_id: (!msg_id.is_empty()).then_some(msg_id),
                                native_parent_turn_id: None,
                                metadata: run_id.map(|rid| json!({ "runId": rid })),
                            },
                        ));
                    }

                    extra_msgs.sort_by(|a, b| {
                        a.0.cmp(&b.0)
                            .then_with(|| a.1.cmp(&b.1))
                            .then_with(|| a.2.cmp(&b.2))
                            .then_with(|| a.3.cmp(&b.3))
                    });
                    turns.extend(extra_msgs.into_iter().map(|(_, _, _, _, t)| t));
                }
            }
        }
    }

    for (idx, turn) in turns.iter_mut().enumerate() {
        turn.step_index = Some((idx as u64) + 1);
    }

    let first_turn_ts = turns.first().map(|t| t.created_at.clone());
    let last_turn_ts = turns.last().map(|t| t.created_at.clone());
    let created_at = first_turn_ts
        .map(|ft| ft.min(thread_created_at.clone()))
        .unwrap_or(thread_created_at);
    let updated_at = last_turn_ts
        .map(|lt| lt.max(thread_updated_at.clone()))
        .unwrap_or(thread_updated_at);

    let filtered_turns = filter_turns_since_step(turns, opts.since_step_index);
    let models_vec: Vec<String> = models_used.into_iter().collect();

    let title_candidate = raw_title
        .as_deref()
        .filter(|t| !is_placeholder_thread_title(t));
    let title = derive_session_title(
        &[title_candidate, first_user_text.as_deref()],
        "T3 Code",
        &thread_id,
    );

    let context_md = synthesize_markdown_context(
        HarnessId::T3code,
        &title,
        &thread_id,
        project_path.as_deref(),
        &models_vec,
        &filtered_turns,
    );

    let mut meta_map = Map::new();
    if !models_vec.is_empty() {
        meta_map.insert("modelsUsed".to_string(), json!(models_vec));
    }
    if let Some(ref dp) = default_provider {
        meta_map.insert("defaultProvider".to_string(), Value::String(dp.clone()));
    }
    if let Some(ref pid) = project_id {
        meta_map.insert("t3codeProjectId".to_string(), Value::String(pid.clone()));
    }
    if let Some(ref p_title) = project_meta.and_then(|p| p.title.clone()) {
        meta_map.insert("t3codeProjectTitle".to_string(), Value::String(p_title.clone()));
    }
    if let Some(ref wt) = worktree_path {
        meta_map.insert("worktreePath".to_string(), Value::String(wt.clone()));
    }
    meta_map.insert("t3codeSchema".to_string(), Value::String("v2".to_string()));

    Some(T3ExportEntry {
        session: ExportedSession {
            harness: HarnessId::T3code,
            conversation_id: thread_id,
            title,
            project_path,
            workspace_paths,
            code_commit_sha: None,
            code_branch: branch,
            tags: vec!["t3code".to_string()],
            created_at,
            updated_at,
            turns: filtered_turns,
            artifacts: Vec::new(),
            context_markdown: Some(context_md),
            metadata: Some(Value::Object(meta_map)),
        },
        schema_rank: 2,
    })
}

fn export_v1_thread(
    conn: &Connection,
    tables: &HashSet<String>,
    projects: &HashMap<String, T3ProjectMeta>,
    db_path: &Path,
    conversation_id: &str,
    opts: &ExportOptions,
) -> Option<T3ExportEntry> {
    if !tables.contains("projection_threads") {
        return None;
    }
    let t_cols = list_sqlite_columns(conn, "projection_threads");
    if !t_cols.contains("thread_id") {
        return None;
    }

    let t_sql = format!(
        "SELECT thread_id, {}, {}, {}, {}, {}, {}, {}, {} \
         FROM projection_threads WHERE thread_id = ?1 LIMIT 1",
        pick_col(&t_cols, &["project_id"], "project_id"),
        pick_col(&t_cols, &["title"], "title"),
        pick_col(&t_cols, &["branch"], "branch"),
        pick_col(&t_cols, &["worktree_path"], "worktree_path"),
        pick_col(&t_cols, &["model_selection_json"], "model_selection_json"),
        pick_col(&t_cols, &["created_at"], "created_at"),
        pick_col(&t_cols, &["updated_at"], "updated_at"),
        pick_col(&t_cols, &["deleted_at"], "deleted_at"),
    );

    let mut stmt = conn.prepare(&t_sql).ok()?;
    let mut rows = stmt.query([conversation_id]).ok()?;
    let row = rows.next().ok()??;

    let thread_id = json_opt_trimmed(row.get_ref(0).ok().map(sql_value_to_json))?;
    let project_id = json_opt_trimmed(row.get_ref(1).ok().map(sql_value_to_json));
    let raw_title = json_opt_trimmed(row.get_ref(2).ok().map(sql_value_to_json));
    let branch = json_opt_trimmed(row.get_ref(3).ok().map(sql_value_to_json));
    let worktree_path = json_opt_trimmed(row.get_ref(4).ok().map(sql_value_to_json));
    let model_sel_str = json_opt_trimmed(row.get_ref(5).ok().map(sql_value_to_json));
    let created_val = row.get_ref(6).ok().map(sql_value_to_json);
    let updated_val = row.get_ref(7).ok().map(sql_value_to_json);
    let deleted_at = json_opt_trimmed(row.get_ref(8).ok().map(sql_value_to_json));

    if deleted_at.is_some() {
        return None;
    }

    let fallback_iso = safe_stat_mtime_iso(db_path);
    let thread_created_at = created_val
        .as_ref()
        .and_then(normalize_timestamp)
        .unwrap_or_else(|| fallback_iso.clone());
    let thread_updated_at = updated_val
        .as_ref()
        .and_then(normalize_timestamp)
        .unwrap_or_else(|| thread_created_at.clone());

    let session_provider: Option<String> = if tables.contains("projection_thread_sessions") {
        let s_cols = list_sqlite_columns(conn, "projection_thread_sessions");
        if s_cols.contains("thread_id") && s_cols.contains("provider_name") {
            conn.query_row(
                "SELECT provider_name FROM projection_thread_sessions WHERE thread_id = ?1 LIMIT 1",
                [&thread_id],
                |r| r.get::<_, Option<String>>(0),
            )
            .ok()
            .flatten()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        } else {
            None
        }
    } else {
        None
    };

    let model_sel_val = model_sel_str
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    let default_model =
        extract_model_from_selection(model_sel_val.as_ref(), session_provider.as_deref());

    let project_meta = project_id.as_deref().and_then(|pid| projects.get(pid));
    let (project_path, workspace_paths) = build_workspace_paths(
        worktree_path.as_deref(),
        project_meta.and_then(|p| p.workspace_root.as_deref()),
        None,
    );

    let mut turns: Vec<ExportedTurn> = Vec::new();
    let mut models_used: BTreeSet<String> = BTreeSet::new();
    let mut first_user_text: Option<String> = None;

    if tables.contains("projection_thread_messages") {
        let m_cols = list_sqlite_columns(conn, "projection_thread_messages");
        if m_cols.contains("thread_id") {
            let m_order = if m_cols.contains("created_at") {
                "ORDER BY created_at ASC, rowid ASC"
            } else {
                "ORDER BY rowid ASC"
            };
            let m_sql = format!(
                "SELECT {}, {}, {}, {}, {} FROM projection_thread_messages \
                 WHERE thread_id = ?1 {m_order}",
                pick_col(&m_cols, &["message_id", "id"], "message_id"),
                pick_col(&m_cols, &["role"], "role"),
                pick_col(&m_cols, &["text", "content"], "text"),
                pick_col(&m_cols, &["created_at"], "created_at"),
                pick_col(&m_cols, &["attachments_json"], "attachments_json"),
            );
            if let Ok(mut m_stmt) = conn.prepare(&m_sql) {
                if let Ok(mut m_rows) = m_stmt.query([&thread_id]) {
                    while let Ok(Some(m_row)) = m_rows.next() {
                        let msg_id =
                            json_opt_trimmed(m_row.get_ref(0).ok().map(sql_value_to_json));
                        let role_str =
                            json_opt_trimmed(m_row.get_ref(1).ok().map(sql_value_to_json))
                                .unwrap_or_default();
                        let text = json_opt_trimmed(m_row.get_ref(2).ok().map(sql_value_to_json));
                        let created_v = m_row.get_ref(3).ok().map(sql_value_to_json);
                        let attachments_raw =
                            json_opt_trimmed(m_row.get_ref(4).ok().map(sql_value_to_json));

                        let role = match role_str.to_ascii_lowercase().as_str() {
                            "user" => TurnRole::User,
                            "assistant" => TurnRole::Assistant,
                            "system" => {
                                if !opts.include_system_messages {
                                    continue;
                                }
                                TurnRole::System
                            }
                            _ => continue,
                        };

                        let content = match text {
                            Some(t) => t,
                            None => {
                                let att_note = attachments_raw
                                    .as_deref()
                                    .and_then(|s| serde_json::from_str::<Value>(s).ok())
                                    .and_then(|v| {
                                        let mut tmp = Map::new();
                                        tmp.insert("attachments".to_string(), v);
                                        extract_attachments_note(&tmp)
                                    });
                                match att_note {
                                    Some(n) => n,
                                    None => continue,
                                }
                            }
                        };

                        if role == TurnRole::User && first_user_text.is_none() {
                            first_user_text = Some(content.clone());
                        }

                        let model = if role == TurnRole::Assistant {
                            if let Some(ref m) = default_model {
                                models_used.insert(m.clone());
                            }
                            default_model.clone()
                        } else {
                            None
                        };

                        let ts = created_v
                            .as_ref()
                            .and_then(normalize_timestamp)
                            .unwrap_or_else(|| thread_updated_at.clone());

                        turns.push(ExportedTurn {
                            step_index: Some((turns.len() as u64) + 1),
                            role,
                            turn_type: if role == TurnRole::System {
                                TurnType::SystemEvent
                            } else {
                                TurnType::Message
                            },
                            content,
                            thinking: None,
                            tool_calls: Vec::new(),
                            model,
                            status: TurnStatus::Completed,
                            usage: None,
                            code_provenance: None,
                            created_at: ts,
                            native_turn_id: msg_id,
                            native_parent_turn_id: None,
                            metadata: None,
                        });
                    }
                }
            }
        }
    }

    let first_turn_ts = turns.first().map(|t| t.created_at.clone());
    let last_turn_ts = turns.last().map(|t| t.created_at.clone());
    let created_at = first_turn_ts
        .map(|ft| ft.min(thread_created_at.clone()))
        .unwrap_or(thread_created_at);
    let updated_at = last_turn_ts
        .map(|lt| lt.max(thread_updated_at.clone()))
        .unwrap_or(thread_updated_at);

    let filtered_turns = filter_turns_since_step(turns, opts.since_step_index);
    let models_vec: Vec<String> = models_used.into_iter().collect();

    let title_candidate = raw_title
        .as_deref()
        .filter(|t| !is_placeholder_thread_title(t));
    let title = derive_session_title(
        &[title_candidate, first_user_text.as_deref()],
        "T3 Code",
        &thread_id,
    );

    let context_md = synthesize_markdown_context(
        HarnessId::T3code,
        &title,
        &thread_id,
        project_path.as_deref(),
        &models_vec,
        &filtered_turns,
    );

    let mut meta_map = Map::new();
    if !models_vec.is_empty() {
        meta_map.insert("modelsUsed".to_string(), json!(models_vec));
    }
    if let Some(ref sp) = session_provider {
        meta_map.insert("defaultProvider".to_string(), Value::String(sp.clone()));
    }
    if let Some(ref pid) = project_id {
        meta_map.insert("t3codeProjectId".to_string(), Value::String(pid.clone()));
    }
    if let Some(ref wt) = worktree_path {
        meta_map.insert("worktreePath".to_string(), Value::String(wt.clone()));
    }
    meta_map.insert("t3codeSchema".to_string(), Value::String("v1".to_string()));

    Some(T3ExportEntry {
        session: ExportedSession {
            harness: HarnessId::T3code,
            conversation_id: thread_id,
            title,
            project_path,
            workspace_paths,
            code_commit_sha: None,
            code_branch: branch,
            tags: vec!["t3code".to_string()],
            created_at,
            updated_at,
            turns: filtered_turns,
            artifacts: Vec::new(),
            context_markdown: Some(context_md),
            metadata: Some(Value::Object(meta_map)),
        },
        schema_rank: 1,
    })
}

// ---------------------------------------------------------------------------
// HarnessAdapter Implementation
// ---------------------------------------------------------------------------

#[async_trait::async_trait]
impl HarnessAdapter for T3CodeAdapter {
    fn id(&self) -> HarnessId {
        HarnessId::T3code
    }

    fn display_name(&self) -> &'static str {
        "T3 Code"
    }

    async fn detect(&self, env: &AdapterEnv) -> AdapterResult<HarnessDetection> {
        let mut tcc_blocked: Option<PathBuf> = None;

        for root in self.resolve_roots(env) {
            if env.is_tcc_protected(&root) {
                tcc_blocked.get_or_insert(root);
                continue;
            }

            for candidate in [
                root.join("userdata").join("statev2.sqlite"),
                root.join("statev2.sqlite"),
                root.join("userdata").join("state.sqlite"),
                root.join("state.sqlite"),
                root.join("userdata"),
                root.join("bin").join("t3"),
            ] {
                if !env.is_tcc_protected(&candidate) && candidate.exists() {
                    return Ok(HarnessDetection {
                        harness: self.id(),
                        display_name: self.display_name().to_string(),
                        detected: true,
                        data_dir: Some(candidate),
                        details: None,
                    });
                }
            }
        }

        if let Some(blocked) = tcc_blocked {
            return Ok(HarnessDetection {
                harness: self.id(),
                display_name: self.display_name().to_string(),
                detected: false,
                data_dir: None,
                details: Some(format!(
                    "Skipped macOS TCC-protected path: {}",
                    blocked.display()
                )),
            });
        }

        if let Some(bin) = find_binary("t3", env).or_else(|| find_binary("t3code", env)) {
            return Ok(HarnessDetection {
                harness: self.id(),
                display_name: self.display_name().to_string(),
                detected: true,
                data_dir: Some(bin),
                details: None,
            });
        }

        if let Some(app) = find_mac_app(T3CODE_MACOS_APPS, env) {
            return Ok(HarnessDetection {
                harness: self.id(),
                display_name: self.display_name().to_string(),
                detected: true,
                data_dir: Some(app),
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
        let (dbs, tcc_blocked) = self.list_state_dbs(&env);
        if dbs.is_empty() && tcc_blocked.is_some() {
            return Ok(Vec::new());
        }

        let mut by_id: HashMap<String, T3SummaryEntry> = HashMap::new();
        for db_path in dbs {
            let entries = with_readonly_sqlite_or_default(&db_path, Vec::new(), |conn| {
                let tables = list_sqlite_tables(conn);
                let projects = load_projects_map(conn, &tables);
                let mut combined =
                    list_v2_summaries(conn, &tables, &projects, &db_path, &env, filter);
                combined.extend(list_v1_summaries(
                    conn, &tables, &projects, &db_path, &env, filter,
                ));
                Ok(combined)
            });

            for entry in entries {
                let replace = match by_id.get(&entry.summary.conversation_id) {
                    None => true,
                    Some(prev) => {
                        let cand_key = (
                            u8::from(entry.step_count > 0),
                            entry.schema_rank,
                            entry.step_count,
                        );
                        let prev_key = (
                            u8::from(prev.step_count > 0),
                            prev.schema_rank,
                            prev.step_count,
                        );
                        cand_key > prev_key
                    }
                };
                if replace {
                    by_id.insert(entry.summary.conversation_id.clone(), entry);
                }
            }
        }

        let mut summaries: Vec<LiveSessionSummary> =
            by_id.into_values().map(|entry| entry.summary).collect();
        summaries.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.conversation_id.cmp(&b.conversation_id))
        });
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
        let (dbs, tcc_blocked) = self.list_state_dbs(&env);

        let mut best: Option<T3ExportEntry> = None;
        for db_path in dbs {
            let candidates = with_readonly_sqlite_or_default(&db_path, Vec::new(), |conn| {
                let tables = list_sqlite_tables(conn);
                let projects = load_projects_map(conn, &tables);
                let mut found = Vec::new();
                if let Some(v2) =
                    export_v2_thread(conn, &tables, &projects, &db_path, conversation_id, opts)
                {
                    found.push(v2);
                }
                if let Some(v1) =
                    export_v1_thread(conn, &tables, &projects, &db_path, conversation_id, opts)
                {
                    found.push(v1);
                }
                Ok(found)
            });

            for cand in candidates {
                let replace = match best {
                    None => true,
                    Some(ref prev) => {
                        let cand_key = (
                            u8::from(!cand.session.turns.is_empty()),
                            cand.schema_rank,
                            cand.session.turns.len(),
                        );
                        let prev_key = (
                            u8::from(!prev.session.turns.is_empty()),
                            prev.schema_rank,
                            prev.session.turns.len(),
                        );
                        cand_key > prev_key
                    }
                };
                if replace {
                    best = Some(cand);
                }
            }
        }

        if let Some(entry) = best {
            return Ok(entry.session);
        }
        if let Some(blocked) = tcc_blocked {
            return Err(AdapterError::TccProtectedPath {
                path: blocked.display().to_string(),
            });
        }
        Err(AdapterError::ConversationNotFound {
            harness: self.id(),
            conversation_id: conversation_id.to_string(),
        })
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
