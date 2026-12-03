//! Tier 2 Adapter #10: `hermes` (Hermes Agent).
//!
//! Features:
//! - Honors `HERMES_HOME` env override; defaults to `$LOCALAPPDATA/hermes` on Windows or `~/.hermes`
//! - Strictly read-only WAL-safe SQLite reader across main `state.db` and `profiles/*/state.db`
//!   (prefixing profiled conversation IDs as `<profile>:<session_id>`)
//! - Dynamic schema probing (`sessions` + `messages`) with corrupt SQLite resilience
//! - Hermetic binary detection (`hermes`), `RestoreMode::Handoff`, and macOS TCC zero-syscall protection

use crate::error::{AdapterError, AdapterResult};
use crate::generic::handoff::create_handoff_restore;
use crate::generic::message_parser::build_turns_from_generic_records;
use crate::generic::sqlite_driver::{
    is_safe_sql_ident, list_sqlite_columns, list_sqlite_tables, sql_value_to_json,
    with_readonly_sqlite_or_default,
};
use crate::generic::utils::{
    derive_session_title, filter_turns_since_step, find_binary, normalize_timestamp, now_iso,
    parse_timestamp_ms, paths_match_project, resolve_path_lexical, safe_stat_mtime_ms,
    synthesize_markdown_context,
};
use crate::types::{
    AdapterEnv, ExportOptions, ExportedSession, ExportedTurn, HarnessAdapter, HarnessDetection,
    HydratedHeadSnapshot, ListFilter, LiveSessionSummary, RestoreOptions, RestoreResult,
};
use huma_core::ids::HarnessId;
use serde_json::{json, Map, Value};
use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default)]
pub struct HermesAdapter {
    pub hermes_home_override: Option<PathBuf>,
    pub default_env: Option<AdapterEnv>,
}

impl HermesAdapter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_env(env: AdapterEnv) -> Self {
        Self {
            hermes_home_override: None,
            default_env: Some(env),
        }
    }

    pub fn with_dir(hermes_home: PathBuf) -> Self {
        Self {
            hermes_home_override: Some(hermes_home),
            default_env: None,
        }
    }

    fn effective_env(&self, override_env: Option<&AdapterEnv>) -> AdapterEnv {
        override_env
            .cloned()
            .or_else(|| self.default_env.clone())
            .unwrap_or_else(AdapterEnv::current)
    }

    pub fn resolve_home(&self, env: &AdapterEnv) -> PathBuf {
        if let Some(ref custom) = self.hermes_home_override {
            return custom.clone();
        }
        if let Some(env_dir) = env.env_var("HERMES_HOME") {
            return resolve_path_lexical(env, env_dir);
        }
        if env.is_windows {
            if let Some(local) = env.env_var("LOCALAPPDATA") {
                return resolve_path_lexical(env, local).join("hermes");
            }
        }
        env.home_dir.join(".hermes")
    }

    fn list_state_dbs(&self, env: &AdapterEnv) -> (Vec<(PathBuf, Option<String>)>, Option<PathBuf>) {
        let hermes_home = self.resolve_home(env);
        if env.is_tcc_protected(&hermes_home) {
            return (Vec::new(), Some(hermes_home));
        }

        let mut dbs = Vec::new();
        let main_db = hermes_home.join("state.db");
        if !env.is_tcc_protected(&main_db) && main_db.is_file() {
            dbs.push((main_db, None));
        }

        let profiles_dir = hermes_home.join("profiles");
        if !env.is_tcc_protected(&profiles_dir) && profiles_dir.is_dir() {
            if let Ok(entries) = fs::read_dir(&profiles_dir) {
                let mut profile_dbs = Vec::new();
                for entry in entries.flatten() {
                    if !entry.file_type().is_ok_and(|ft| ft.is_dir()) {
                        continue;
                    }
                    let profile_name = entry.file_name().to_string_lossy().into_owned();
                    let profile_db = entry.path().join("state.db");
                    if !env.is_tcc_protected(&profile_db) && profile_db.is_file() {
                        profile_dbs.push((profile_db, Some(profile_name)));
                    }
                }
                profile_dbs.sort_by(|a, b| a.1.cmp(&b.1));
                dbs.extend(profile_dbs);
            }
        }

        (dbs, None)
    }

    fn load_all_sessions(
        &self,
        env: &AdapterEnv,
        opts: &ExportOptions,
    ) -> (Vec<ParsedHermesSession>, Option<PathBuf>) {
        let (dbs, tcc_blocked) = self.list_state_dbs(env);
        if tcc_blocked.is_some() {
            return (Vec::new(), tcc_blocked);
        }
        let mut sessions = Vec::new();
        for (db_path, profile) in dbs {
            sessions.extend(read_hermes_state_db(&db_path, profile.as_deref(), opts));
        }
        (sessions, None)
    }
}

#[derive(Debug, Clone)]
struct ParsedHermesSession {
    session_id: String,
    cwd: Option<String>,
    title: String,
    turns: Vec<ExportedTurn>,
    models_used: Vec<String>,
    first_timestamp: String,
    last_timestamp: String,
    db_path: PathBuf,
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

fn read_hermes_state_db(
    db_path: &Path,
    profile_prefix: Option<&str>,
    opts: &ExportOptions,
) -> Vec<ParsedHermesSession> {
    with_readonly_sqlite_or_default(db_path, Vec::new(), |conn| {
        let tables = list_sqlite_tables(conn);
        if !tables.contains("sessions") || !tables.contains("messages") {
            return Ok(Vec::new());
        }

        let sess_cols = list_sqlite_columns(conn, "sessions");
        let msg_cols = list_sqlite_columns(conn, "messages");

        let fk_col = if msg_cols.contains("session_id") {
            "session_id"
        } else if msg_cols.contains("conversation_id") {
            "conversation_id"
        } else {
            return Ok(Vec::new());
        };

        let msg_order = if msg_cols.contains("timestamp") {
            "timestamp ASC, rowid ASC"
        } else if msg_cols.contains("created_at") {
            "created_at ASC, rowid ASC"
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
                &["cwd", "working_dir", "workspace_path", "project_path"],
                "cwd"
            ),
            pick_col(&sess_cols, &["model", "model_name"], "model"),
            pick_col(
                &sess_cols,
                &["started_at", "created_at", "timestamp"],
                "started_at"
            ),
            pick_col(
                &sess_cols,
                &["ended_at", "updated_at", "last_active_at"],
                "ended_at"
            ),
        );

        let mut sess_stmt = conn.prepare(&sess_sql)?;
        let mut sess_rows = sess_stmt.query([])?;

        let msg_sql = format!(
            "SELECT
                {},
                {},
                {},
                {},
                {},
                {}
             FROM messages WHERE {fk_col} = ?1 ORDER BY {msg_order}",
            pick_col(&msg_cols, &["role", "sender"], "role"),
            pick_col(&msg_cols, &["content", "text", "body"], "content"),
            pick_col(&msg_cols, &["reasoning", "thinking"], "reasoning"),
            pick_col(&msg_cols, &["tool_calls", "toolCalls"], "tool_calls"),
            pick_col(&msg_cols, &["model"], "model"),
            pick_col(&msg_cols, &["timestamp", "created_at"], "timestamp"),
        );

        let mut results = Vec::new();
        while let Some(s_row) = sess_rows.next()? {
            let Some(raw_id) = json_opt_trimmed(s_row.get_ref(0).ok().map(sql_value_to_json))
            else {
                continue;
            };
            let title_col = json_opt_trimmed(s_row.get_ref(1).ok().map(sql_value_to_json));
            let cwd = json_opt_trimmed(s_row.get_ref(2).ok().map(sql_value_to_json));
            let row_model = json_opt_trimmed(s_row.get_ref(3).ok().map(sql_value_to_json));
            let started_at_val = s_row.get_ref(4).ok().map(sql_value_to_json);
            let ended_at_val = s_row.get_ref(5).ok().map(sql_value_to_json);

            let mut records: Vec<Value> = Vec::new();
            if let Ok(mut m_stmt) = conn.prepare(&msg_sql) {
                if let Ok(mut m_rows) = m_stmt.query([&raw_id]) {
                    while let Ok(Some(m_row)) = m_rows.next() {
                        let role = m_row.get_ref(0).ok().map(sql_value_to_json);
                        let content_raw = m_row.get_ref(1).ok().map(sql_value_to_json);
                        let reasoning = m_row.get_ref(2).ok().map(sql_value_to_json);
                        let tool_calls = m_row.get_ref(3).ok().map(sql_value_to_json);
                        let msg_model = json_opt_trimmed(m_row.get_ref(4).ok().map(sql_value_to_json));
                        let ts = m_row.get_ref(5).ok().map(sql_value_to_json);

                        let content_val = match content_raw {
                            Some(Value::String(s)) => {
                                let trimmed = s.trim();
                                if trimmed.starts_with('[') || trimmed.starts_with('{') {
                                    match serde_json::from_str::<Value>(trimmed) {
                                        Ok(Value::Array(arr)) => Value::Array(arr),
                                        _ => Value::String(s),
                                    }
                                } else {
                                    Value::String(s)
                                }
                            }
                            Some(other) => other,
                            None => Value::Null,
                        };

                        let mut map = Map::new();
                        if let Some(r) = role {
                            map.insert("role".into(), r);
                        }
                        map.insert("content".into(), content_val);
                        if let Some(r) = reasoning.filter(|v| !v.is_null()) {
                            map.insert("reasoning".into(), r);
                        }
                        if let Some(tc) = tool_calls.filter(|v| !v.is_null()) {
                            map.insert("tool_calls".into(), tc);
                        }
                        if let Some(m) = msg_model.or_else(|| row_model.clone()) {
                            map.insert("model".into(), Value::String(m));
                        }
                        if let Some(t) = ts.filter(|v| !v.is_null()) {
                            map.insert("timestamp".into(), t);
                        }
                        records.push(Value::Object(map));
                    }
                }
            }

            let built = build_turns_from_generic_records(HarnessId::Hermes, &records, opts);
            let mut models_set: BTreeSet<String> = built.models_used.into_iter().collect();
            if let Some(m) = row_model {
                models_set.insert(m);
            }

            let first_ts = started_at_val
                .as_ref()
                .and_then(normalize_timestamp)
                .or(built.first_timestamp)
                .unwrap_or_else(now_iso);
            let last_ts = ended_at_val
                .as_ref()
                .and_then(normalize_timestamp)
                .or(built.last_timestamp)
                .unwrap_or_else(|| first_ts.clone());

            let full_id = match profile_prefix {
                Some(prefix) => format!("{prefix}:{raw_id}"),
                None => raw_id.clone(),
            };

            results.push(ParsedHermesSession {
                session_id: full_id,
                cwd,
                title: derive_session_title(
                    &[title_col.as_deref(), built.first_user_text.as_deref()],
                    "Hermes Agent",
                    &raw_id,
                ),
                turns: built.turns,
                models_used: models_set.into_iter().collect(),
                first_timestamp: first_ts,
                last_timestamp: last_ts,
                db_path: db_path.to_path_buf(),
            });
        }

        Ok(results)
    })
}

#[async_trait::async_trait]
impl HarnessAdapter for HermesAdapter {
    fn id(&self) -> HarnessId {
        HarnessId::Hermes
    }

    fn display_name(&self) -> &'static str {
        "Hermes Agent"
    }

    async fn detect(&self, env: &AdapterEnv) -> AdapterResult<HarnessDetection> {
        let hermes_home = self.resolve_home(env);
        let main_db = hermes_home.join("state.db");
        if !env.is_tcc_protected(&main_db) && main_db.exists() {
            return Ok(HarnessDetection {
                harness: self.id(),
                display_name: self.display_name().to_string(),
                detected: true,
                data_dir: Some(main_db),
                details: None,
            });
        }
        if !env.is_tcc_protected(&hermes_home) && hermes_home.exists() {
            return Ok(HarnessDetection {
                harness: self.id(),
                display_name: self.display_name().to_string(),
                detected: true,
                data_dir: Some(hermes_home),
                details: None,
            });
        }
        if let Some(bin) = find_binary("hermes", env) {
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
            let updated_mtime_ms =
                parse_timestamp_ms(&s.last_timestamp).or_else(|| safe_stat_mtime_ms(&s.db_path));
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
                has_native_store: true,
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
        if let Some(blocked) = tcc_blocked {
            return Err(AdapterError::TccProtectedPath {
                path: blocked.display().to_string(),
            });
        }

        let Some(m) = sessions
            .into_iter()
            .find(|s| s.session_id == conversation_id)
        else {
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
            tags: vec!["hermes".to_string()],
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
            Some("hermes"),
        )
    }
}
