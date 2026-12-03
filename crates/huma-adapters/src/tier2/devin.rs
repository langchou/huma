//! Tier 2 Adapter #11: `devin` (Devin CLI).
//!
//! Features:
//! - Honors `DEVIN_SESSIONS_DIR`, `$XDG_DATA_HOME/devin/cli`, `$XDG_CONFIG_HOME/devin`, and Windows `%APPDATA%\devin`
//! - Reads BOTH SQLite `sessions.db` (`sessions` + `message_nodes`/`messages`, strictly read-only WAL-safe)
//!   AND per-session `sessions/<id>/log.jsonl` (+ optional `meta.json`), deduplicating by `session_id`
//!   keeping the copy with more turns
//! - Hermetic binary detection (`devin`), `RestoreMode::Handoff`, and macOS TCC zero-syscall protection

use crate::error::{AdapterError, AdapterResult};
use crate::generic::handoff::create_handoff_restore;
use crate::generic::message_parser::build_turns_from_generic_records;
use crate::generic::sqlite_driver::{
    is_safe_sql_ident, list_sqlite_columns, list_sqlite_tables, sql_value_to_json,
    with_readonly_sqlite_or_default,
};
use crate::generic::utils::{
    derive_session_title, filter_turns_since_step, find_binary, normalize_timestamp, now_iso,
    parse_timestamp_ms, paths_match_project, resolve_path_lexical, resolve_xdg_config_home,
    resolve_xdg_data_home, safe_stat_mtime_iso, safe_stat_mtime_ms, synthesize_markdown_context,
};
use crate::types::{
    AdapterEnv, ExportOptions, ExportedSession, ExportedTurn, HarnessAdapter, HarnessDetection,
    HydratedHeadSnapshot, ListFilter, LiveSessionSummary, RestoreOptions, RestoreResult,
};
use huma_core::ids::HarnessId;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default)]
pub struct DevinAdapter {
    pub cli_root_override: Option<PathBuf>,
    pub default_env: Option<AdapterEnv>,
}

impl DevinAdapter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_env(env: AdapterEnv) -> Self {
        Self {
            cli_root_override: None,
            default_env: Some(env),
        }
    }

    pub fn with_dir(cli_root: PathBuf) -> Self {
        Self {
            cli_root_override: Some(cli_root),
            default_env: None,
        }
    }

    fn effective_env(&self, override_env: Option<&AdapterEnv>) -> AdapterEnv {
        override_env
            .cloned()
            .or_else(|| self.default_env.clone())
            .unwrap_or_else(AdapterEnv::current)
    }

    /// Returns `(config_dir, cli_roots)`.
    pub fn resolve_dirs(&self, env: &AdapterEnv) -> (PathBuf, Vec<PathBuf>) {
        let config_dir = if env.is_windows {
            env.env_var("APPDATA")
                .map(|s| resolve_path_lexical(env, s).join("devin"))
                .unwrap_or_else(|| resolve_xdg_config_home(env).join("devin"))
        } else {
            resolve_xdg_config_home(env).join("devin")
        };

        let mut cli_roots: Vec<PathBuf> = Vec::new();
        let mut push_unique = |p: PathBuf| {
            if !cli_roots.contains(&p) {
                cli_roots.push(p);
            }
        };

        if let Some(ref custom) = self.cli_root_override {
            push_unique(custom.clone());
            return (config_dir, cli_roots);
        }

        if let Some(env_base) = env.env_var("DEVIN_SESSIONS_DIR") {
            let resolved = resolve_path_lexical(env, env_base);
            push_unique(resolved.join("cli"));
            push_unique(resolved);
        }
        push_unique(resolve_xdg_data_home(env).join("devin").join("cli"));
        if env.is_windows {
            if let Some(appdata) = env.env_var("APPDATA") {
                push_unique(resolve_path_lexical(env, appdata).join("devin").join("cli"));
            }
        }
        (config_dir, cli_roots)
    }

    fn load_all_sessions(
        &self,
        env: &AdapterEnv,
        opts: &ExportOptions,
    ) -> (Vec<ParsedDevinSession>, Option<PathBuf>) {
        let (_, cli_roots) = self.resolve_dirs(env);
        let mut by_id: HashMap<String, ParsedDevinSession> = HashMap::new();
        let mut tcc_blocked: Option<PathBuf> = None;

        let mut merge = |list: Vec<ParsedDevinSession>| {
            for item in list {
                if item.turns.is_empty() {
                    continue;
                }
                let replace = match by_id.get(&item.session_id) {
                    None => true,
                    Some(prev) => item.turns.len() > prev.turns.len(),
                };
                if replace {
                    by_id.insert(item.session_id.clone(), item);
                }
            }
        };

        for root in cli_roots {
            if env.is_tcc_protected(&root) {
                tcc_blocked.get_or_insert(root);
                continue;
            }
            let db_path = root.join("sessions.db");
            if !env.is_tcc_protected(&db_path) && db_path.is_file() {
                merge(read_devin_sqlite_db(&db_path, opts));
            }
            let sessions_dir = root.join("sessions");
            if !env.is_tcc_protected(&sessions_dir) && sessions_dir.is_dir() {
                if let Ok(entries) = fs::read_dir(&sessions_dir) {
                    for entry in entries.flatten() {
                        if !entry.file_type().is_ok_and(|ft| ft.is_dir()) {
                            continue;
                        }
                        let dir_id = entry.file_name().to_string_lossy().into_owned();
                        if let Some(parsed) = parse_devin_log_dir(&entry.path(), &dir_id, opts) {
                            merge(vec![parsed]);
                        }
                    }
                }
            }
        }

        (by_id.into_values().collect(), tcc_blocked)
    }
}

#[derive(Debug, Clone)]
struct ParsedDevinSession {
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

fn pick_col(cols: &HashSet<String>, names: &[&str], alias: &str) -> String {
    for n in names {
        if is_safe_sql_ident(n) && cols.contains(*n) {
            return format!("{n} AS {alias}");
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

fn read_devin_sqlite_db(db_path: &Path, opts: &ExportOptions) -> Vec<ParsedDevinSession> {
    with_readonly_sqlite_or_default(db_path, Vec::new(), |conn| {
        let tables = list_sqlite_tables(conn);
        if !tables.contains("sessions") {
            return Ok(Vec::new());
        }
        let msg_table = if tables.contains("message_nodes") {
            "message_nodes"
        } else if tables.contains("messages") {
            "messages"
        } else {
            return Ok(Vec::new());
        };

        let sess_cols = list_sqlite_columns(conn, "sessions");
        let msg_cols = list_sqlite_columns(conn, msg_table);
        if !msg_cols.contains("session_id") {
            return Ok(Vec::new());
        }

        let order_expr = if msg_cols.contains("created_at") {
            "created_at ASC, rowid ASC"
        } else if msg_cols.contains("timestamp") {
            "timestamp ASC, rowid ASC"
        } else {
            "rowid ASC"
        };

        let sess_sql = format!(
            "SELECT
                {},
                {},
                {},
                {},
                {},
                {}
             FROM sessions",
            pick_col(&sess_cols, &["id", "session_id"], "id"),
            pick_col(&sess_cols, &["title", "name", "summary"], "title"),
            pick_col(
                &sess_cols,
                &["cwd", "working_dir", "repo_path", "workspace_path"],
                "cwd"
            ),
            pick_col(&sess_cols, &["model", "model_name"], "model"),
            pick_col(
                &sess_cols,
                &["created_at", "started_at", "timestamp"],
                "created_at"
            ),
            pick_col(&sess_cols, &["updated_at", "last_activity_at"], "updated_at"),
        );

        let msg_sql = format!(
            "SELECT
                {},
                {},
                {},
                {},
                {}
             FROM {msg_table} WHERE session_id = ?1 ORDER BY {order_expr}",
            pick_col(&msg_cols, &["role", "sender", "type"], "role"),
            pick_col(&msg_cols, &["content", "text", "message"], "content"),
            pick_col(&msg_cols, &["data", "payload", "json"], "data"),
            pick_col(&msg_cols, &["model"], "model"),
            pick_col(&msg_cols, &["created_at", "timestamp"], "created_at"),
        );

        let mut sess_stmt = conn.prepare(&sess_sql)?;
        let mut sess_rows = sess_stmt.query([])?;
        let mut results = Vec::new();

        while let Some(s_row) = sess_rows.next()? {
            let Some(sid) = json_opt_trimmed(s_row.get_ref(0).ok().map(sql_value_to_json)) else {
                continue;
            };
            let title_col = json_opt_trimmed(s_row.get_ref(1).ok().map(sql_value_to_json));
            let cwd = json_opt_trimmed(s_row.get_ref(2).ok().map(sql_value_to_json));
            let row_model = json_opt_trimmed(s_row.get_ref(3).ok().map(sql_value_to_json));
            let created_val = s_row.get_ref(4).ok().map(sql_value_to_json);
            let updated_val = s_row.get_ref(5).ok().map(sql_value_to_json);

            let mut records: Vec<Value> = Vec::new();
            if let Ok(mut m_stmt) = conn.prepare(&msg_sql) {
                if let Ok(mut m_rows) = m_stmt.query([&sid]) {
                    while let Ok(Some(m_row)) = m_rows.next() {
                        let role = m_row.get_ref(0).ok().map(sql_value_to_json);
                        let content_raw = m_row.get_ref(1).ok().map(sql_value_to_json);
                        let data_raw = m_row.get_ref(2).ok().map(sql_value_to_json);
                        let msg_model =
                            json_opt_trimmed(m_row.get_ref(3).ok().map(sql_value_to_json));
                        let ts = m_row.get_ref(4).ok().map(sql_value_to_json);

                        let mut rec = Map::new();
                        if let Some(Value::String(ref d_str)) = data_raw {
                            if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(d_str) {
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
                                let parsed_c = if let Some(s) = c.as_str() {
                                    match serde_json::from_str::<Value>(s.trim()) {
                                        Ok(v @ (Value::Array(_) | Value::Object(_))) => v,
                                        _ => c,
                                    }
                                } else {
                                    c
                                };
                                rec.insert("content".into(), parsed_c);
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

            let built = build_turns_from_generic_records(HarnessId::Devin, &records, opts);
            let first_ts = created_val
                .as_ref()
                .and_then(normalize_timestamp)
                .or(built.first_timestamp)
                .unwrap_or_else(now_iso);
            let last_ts = updated_val
                .as_ref()
                .and_then(normalize_timestamp)
                .or(built.last_timestamp)
                .unwrap_or_else(|| first_ts.clone());

            results.push(ParsedDevinSession {
                title: derive_session_title(
                    &[title_col.as_deref(), built.first_user_text.as_deref()],
                    "Devin",
                    &sid,
                ),
                session_id: sid,
                cwd,
                turns: built.turns,
                models_used: built.models_used,
                first_timestamp: first_ts,
                last_timestamp: last_ts,
                source_path: db_path.to_path_buf(),
                from_sqlite: true,
            });
        }
        Ok(results)
    })
}

fn parse_devin_log_dir(
    session_dir: &Path,
    dir_id: &str,
    opts: &ExportOptions,
) -> Option<ParsedDevinSession> {
    let log_path = session_dir.join("log.jsonl");
    if !log_path.is_file() {
        return None;
    }

    let mut session_id = dir_id.to_string();
    let mut cwd: Option<String> = None;
    let mut explicit_title: Option<String> = None;
    let mut meta_created: Option<String> = None;
    let mut meta_updated: Option<String> = None;

    let meta_path = session_dir.join("meta.json");
    if meta_path.is_file() {
        if let Ok(raw) = fs::read_to_string(&meta_path) {
            if let Ok(Value::Object(meta)) = serde_json::from_str::<Value>(&raw) {
                if let Some(s) = meta
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    session_id = s.to_string();
                }
                if let Some(s) = meta
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    explicit_title = Some(s.to_string());
                }
                if let Some(s) = meta
                    .get("cwd")
                    .or_else(|| meta.get("working_dir"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    cwd = Some(s.to_string());
                }
                meta_created = meta
                    .get("created_at")
                    .or_else(|| meta.get("createdAt"))
                    .and_then(normalize_timestamp);
                meta_updated = meta
                    .get("updated_at")
                    .or_else(|| meta.get("updatedAt"))
                    .and_then(normalize_timestamp);
            }
        }
    }

    let raw = fs::read_to_string(&log_path).ok()?;
    let mut records: Vec<Value> = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let Some(entry) = val.as_object() else {
            continue;
        };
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
        if explicit_title.is_none() {
            if let Some(t) = entry
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                explicit_title = Some(t.to_string());
            }
        }
        records.push(val);
    }

    let built = build_turns_from_generic_records(HarnessId::Devin, &records, opts);
    let mtime_iso = safe_stat_mtime_iso(&log_path);

    Some(ParsedDevinSession {
        title: derive_session_title(
            &[explicit_title.as_deref(), built.first_user_text.as_deref()],
            "Devin",
            &session_id,
        ),
        session_id,
        cwd,
        turns: built.turns,
        models_used: built.models_used,
        first_timestamp: meta_created
            .or(built.first_timestamp)
            .unwrap_or_else(|| mtime_iso.clone()),
        last_timestamp: meta_updated.or(built.last_timestamp).unwrap_or(mtime_iso),
        source_path: log_path,
        from_sqlite: false,
    })
}

#[async_trait::async_trait]
impl HarnessAdapter for DevinAdapter {
    fn id(&self) -> HarnessId {
        HarnessId::Devin
    }

    fn display_name(&self) -> &'static str {
        "Devin"
    }

    async fn detect(&self, env: &AdapterEnv) -> AdapterResult<HarnessDetection> {
        let (config_dir, cli_roots) = self.resolve_dirs(env);
        for root in cli_roots {
            if env.is_tcc_protected(&root) {
                continue;
            }
            let db_path = root.join("sessions.db");
            if !env.is_tcc_protected(&db_path) && db_path.exists() {
                return Ok(HarnessDetection {
                    harness: self.id(),
                    display_name: self.display_name().to_string(),
                    detected: true,
                    data_dir: Some(db_path),
                    details: None,
                });
            }
            let sess_dir = root.join("sessions");
            if !env.is_tcc_protected(&sess_dir) && sess_dir.exists() {
                return Ok(HarnessDetection {
                    harness: self.id(),
                    display_name: self.display_name().to_string(),
                    detected: true,
                    data_dir: Some(sess_dir),
                    details: None,
                });
            }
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
        if let Some(bin) = find_binary("devin", env) {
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
        let env = self.effective_env(filter.env.as_ref());
        let default_opts = ExportOptions {
            env: Some(env.clone()),
            include_tool_results: false,
            include_system_messages: false,
            include_native_mirror: false,
            include_full_transcript: false,
            since_step_index: None,
        };
        let (sessions, _) = self.load_all_sessions(&env, &default_opts);
        let mut summaries = Vec::new();
        for s in sessions {
            if let Some(ref target_proj) = filter.project_path {
                let Some(ref cand) = s.cwd else {
                    continue;
                };
                if !paths_match_project(&env, cand, target_proj) {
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
                parent_conversation_id: None,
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
        let env = self.effective_env(opts.env.as_ref());
        let (sessions, tcc_blocked) = self.load_all_sessions(&env, opts);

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
            tags: vec!["devin".to_string()],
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
        let env = self.effective_env(opts.env.as_ref());
        let mut effective_opts = opts.clone();
        effective_opts.env = Some(env);
        create_handoff_restore(
            self.id(),
            self.display_name(),
            snapshot,
            &effective_opts,
            None::<fn(&Path, &Path) -> String>,
            Some("devin"),
        )
    }
}
