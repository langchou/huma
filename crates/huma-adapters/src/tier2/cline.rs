//! Tier 2 Adapter #6: `cline` (Cline CLI / Agent).
//!
//! Features:
//! - Honors `CLINE_DIR` (`~/.cline`) and `CLINE_SESSION_DATA_DIR` (`<cline>/data/sessions`)
//! - Parses per-session folders containing `<id>.json` metadata and `<id>.messages.json`,
//!   `*.messages.json`, or `api_conversation_history.json` via `build_turns_from_generic_records`
//! - Hermetic binary detection (`cline`) and `RestoreMode::Handoff`
//! - Pure-lexical macOS TCC zero-syscall protection

use crate::error::{AdapterError, AdapterResult};
use crate::generic::handoff::create_handoff_restore;
use crate::generic::message_parser::build_turns_from_generic_records;
use crate::generic::utils::{
    derive_session_title, filter_turns_since_step, find_binary, normalize_timestamp,
    parse_timestamp_ms, paths_match_project, resolve_path_lexical, safe_stat_mtime_iso,
    safe_stat_mtime_ms, synthesize_markdown_context,
};
use crate::types::{
    AdapterEnv, ExportOptions, ExportedSession, ExportedTurn, HarnessAdapter, HarnessDetection,
    HydratedHeadSnapshot, ListFilter, LiveSessionSummary, RestoreOptions, RestoreResult,
};
use huma_core::ids::HarnessId;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default)]
pub struct ClineAdapter {
    pub sessions_dir_override: Option<PathBuf>,
    pub default_env: Option<AdapterEnv>,
}

impl ClineAdapter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_env(env: AdapterEnv) -> Self {
        Self {
            sessions_dir_override: None,
            default_env: Some(env),
        }
    }

    pub fn with_dir(sessions_dir: PathBuf) -> Self {
        Self {
            sessions_dir_override: Some(sessions_dir),
            default_env: None,
        }
    }

    fn effective_env(&self, override_env: Option<&AdapterEnv>) -> AdapterEnv {
        override_env
            .cloned()
            .or_else(|| self.default_env.clone())
            .unwrap_or_else(AdapterEnv::current)
    }

    /// Returns `(cline_dir, data_dir, sessions_dir)`.
    pub fn resolve_dirs(&self, env: &AdapterEnv) -> (PathBuf, PathBuf, PathBuf) {
        let cline_dir = env
            .env_var("CLINE_DIR")
            .map(|s| resolve_path_lexical(env, s))
            .unwrap_or_else(|| env.home_dir.join(".cline"));
        let data_dir = cline_dir.join("data");
        let sessions_dir = if let Some(ref custom) = self.sessions_dir_override {
            custom.clone()
        } else if let Some(env_sess) = env.env_var("CLINE_SESSION_DATA_DIR") {
            resolve_path_lexical(env, env_sess)
        } else {
            data_dir.join("sessions")
        };
        (cline_dir, data_dir, sessions_dir)
    }

    fn load_all_sessions(
        &self,
        env: &AdapterEnv,
        opts: &ExportOptions,
    ) -> (Vec<ParsedClineSession>, Option<PathBuf>) {
        let (cline_dir, data_dir, sessions_dir) = self.resolve_dirs(env);
        if env.is_tcc_protected(&sessions_dir) {
            return (Vec::new(), Some(sessions_dir));
        }
        if env.is_tcc_protected(&data_dir) {
            return (Vec::new(), Some(data_dir));
        }
        if env.is_tcc_protected(&cline_dir) {
            return (Vec::new(), Some(cline_dir));
        }
        if !sessions_dir.is_dir() {
            return (Vec::new(), None);
        }

        let mut results = Vec::new();
        let Ok(entries) = fs::read_dir(&sessions_dir) else {
            return (results, None);
        };
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|ft| ft.is_dir()) {
                continue;
            }
            let dir_id = entry.file_name().to_string_lossy().into_owned();
            if let Some(parsed) = parse_cline_session_dir(&entry.path(), &dir_id, opts) {
                if !parsed.turns.is_empty() {
                    results.push(parsed);
                }
            }
        }
        (results, None)
    }
}

#[derive(Debug, Clone)]
struct ParsedClineSession {
    session_id: String,
    cwd: Option<String>,
    title: String,
    turns: Vec<ExportedTurn>,
    models_used: Vec<String>,
    first_timestamp: String,
    last_timestamp: String,
    source_path: PathBuf,
}

fn parse_cline_session_dir(
    session_dir: &Path,
    dir_id: &str,
    opts: &ExportOptions,
) -> Option<ParsedClineSession> {
    let entries: Vec<_> = fs::read_dir(session_dir).ok()?.flatten().collect();

    let mut session_id = dir_id.to_string();
    let mut cwd: Option<String> = None;
    let mut explicit_title: Option<String> = None;
    let mut meta_model: Option<String> = None;
    let mut meta_created: Option<String> = None;
    let mut meta_updated: Option<String> = None;

    let meta_path = session_dir.join(format!("{dir_id}.json"));
    if meta_path.is_file() {
        if let Ok(raw) = fs::read_to_string(&meta_path) {
            if let Ok(Value::Object(meta)) = serde_json::from_str::<Value>(&raw) {
                if let Some(s) = meta
                    .get("id")
                    .or_else(|| meta.get("sessionId"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    session_id = s.to_string();
                }
                if let Some(s) = meta
                    .get("title")
                    .or_else(|| meta.get("task"))
                    .or_else(|| meta.get("name"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    explicit_title = Some(s.to_string());
                }
                if let Some(s) = meta
                    .get("cwd")
                    .or_else(|| meta.get("workspacePath"))
                    .or_else(|| meta.get("workingDirectory"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    cwd = Some(s.to_string());
                }
                if let Some(s) = meta
                    .get("model")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    meta_model = Some(s.to_string());
                }
                meta_created = meta
                    .get("createdAt")
                    .or_else(|| meta.get("created_at"))
                    .or_else(|| meta.get("ts"))
                    .and_then(normalize_timestamp);
                meta_updated = meta
                    .get("updatedAt")
                    .or_else(|| meta.get("updated_at"))
                    .and_then(normalize_timestamp);
            }
        }
    }

    let preferred_msg_name = format!("{dir_id}.messages.json");
    let mut message_files: Vec<String> = entries
        .iter()
        .filter(|e| e.file_type().is_ok_and(|ft| ft.is_file()))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|name| {
            name.ends_with(".messages.json") || name == "api_conversation_history.json"
        })
        .collect();
    message_files.sort_by(|a, b| {
        if a == &preferred_msg_name && b != &preferred_msg_name {
            std::cmp::Ordering::Less
        } else if b == &preferred_msg_name && a != &preferred_msg_name {
            std::cmp::Ordering::Greater
        } else {
            a.cmp(b)
        }
    });

    let mut records: Vec<Value> = Vec::new();
    let mut primary_msg_file: Option<PathBuf> = None;
    for name in message_files {
        let file_path = session_dir.join(&name);
        let Ok(raw) = fs::read_to_string(&file_path) else {
            continue;
        };
        let Ok(parsed) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let arr_opt = match &parsed {
            Value::Array(arr) => Some(arr),
            Value::Object(map) => map.get("messages").and_then(Value::as_array),
            _ => None,
        };
        if let Some(arr) = arr_opt {
            for item in arr {
                if item.is_object() {
                    records.push(item.clone());
                }
            }
        }
        if !records.is_empty() {
            primary_msg_file = Some(file_path);
            break;
        }
    }

    let built = build_turns_from_generic_records(HarnessId::Cline, &records, opts);
    let mut models_set: BTreeSet<String> = built.models_used.into_iter().collect();
    if let Some(m) = meta_model {
        models_set.insert(m);
    }

    let stat_target = primary_msg_file
        .clone()
        .or_else(|| meta_path.is_file().then_some(meta_path))
        .unwrap_or_else(|| session_dir.to_path_buf());
    let mtime_iso = safe_stat_mtime_iso(&stat_target);

    Some(ParsedClineSession {
        title: derive_session_title(
            &[explicit_title.as_deref(), built.first_user_text.as_deref()],
            "Cline",
            &session_id,
        ),
        session_id,
        cwd,
        turns: built.turns,
        models_used: models_set.into_iter().collect(),
        first_timestamp: meta_created
            .or(built.first_timestamp)
            .unwrap_or_else(|| mtime_iso.clone()),
        last_timestamp: meta_updated.or(built.last_timestamp).unwrap_or(mtime_iso),
        source_path: stat_target,
    })
}

#[async_trait::async_trait]
impl HarnessAdapter for ClineAdapter {
    fn id(&self) -> HarnessId {
        HarnessId::Cline
    }

    fn display_name(&self) -> &'static str {
        "Cline"
    }

    async fn detect(&self, env: &AdapterEnv) -> AdapterResult<HarnessDetection> {
        let (_, data_dir, sessions_dir) = self.resolve_dirs(env);
        if !env.is_tcc_protected(&sessions_dir) && sessions_dir.exists() {
            return Ok(HarnessDetection {
                harness: self.id(),
                display_name: self.display_name().to_string(),
                detected: true,
                data_dir: Some(sessions_dir),
                details: None,
            });
        }
        if !env.is_tcc_protected(&data_dir) && data_dir.exists() {
            return Ok(HarnessDetection {
                harness: self.id(),
                display_name: self.display_name().to_string(),
                detected: true,
                data_dir: Some(data_dir),
                details: None,
            });
        }
        if let Some(bin) = find_binary("cline", env) {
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
                has_native_store: false,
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
            tags: vec!["cline".to_string()],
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
            Some("cline"),
        )
    }
}
