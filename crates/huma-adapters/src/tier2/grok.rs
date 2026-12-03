//! Tier 2 Adapter #8: `grok` (Grok Build).
//!
//! Features:
//! - Honors `GROK_HOME` env override; defaults to `~/.grok`
//! - Scans `sessions/<url-encoded-cwd>/<session_id>/{summary.json, chat_history.jsonl, updates.jsonl}`
//! - Decodes URL-encoded workspace directories, falls back to `updates.jsonl` when `chat_history.jsonl` is empty
//! - Directory/config-only detection (no PATH binary false positives) and `RestoreMode::Handoff`
//! - Pure-lexical macOS TCC zero-syscall protection

use crate::error::{AdapterError, AdapterResult};
use crate::generic::handoff::create_handoff_restore;
use crate::generic::jsonl_driver::parse_jsonl_values;
use crate::generic::message_parser::build_turns_from_generic_records;
use crate::generic::utils::{
    derive_session_title, filter_turns_since_step, normalize_timestamp, parse_timestamp_ms,
    paths_match_project, resolve_path_lexical, safe_stat_mtime_iso, safe_stat_mtime_ms,
    synthesize_markdown_context,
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
pub struct GrokAdapter {
    pub grok_home_override: Option<PathBuf>,
    pub default_env: Option<AdapterEnv>,
}

impl GrokAdapter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_env(env: AdapterEnv) -> Self {
        Self {
            grok_home_override: None,
            default_env: Some(env),
        }
    }

    pub fn with_dir(grok_home: PathBuf) -> Self {
        Self {
            grok_home_override: Some(grok_home),
            default_env: None,
        }
    }

    fn effective_env(&self, override_env: Option<&AdapterEnv>) -> AdapterEnv {
        override_env
            .cloned()
            .or_else(|| self.default_env.clone())
            .unwrap_or_else(AdapterEnv::current)
    }

    /// Returns `(grok_home, config_path, sessions_dir)`.
    pub fn resolve_dirs(&self, env: &AdapterEnv) -> (PathBuf, PathBuf, PathBuf) {
        let grok_home = if let Some(ref custom) = self.grok_home_override {
            custom.clone()
        } else if let Some(env_dir) = env.env_var("GROK_HOME") {
            resolve_path_lexical(env, env_dir)
        } else {
            env.home_dir.join(".grok")
        };
        let config_path = grok_home.join("config.toml");
        let sessions_dir = grok_home.join("sessions");
        (grok_home, config_path, sessions_dir)
    }

    fn load_all_sessions(
        &self,
        env: &AdapterEnv,
        opts: &ExportOptions,
    ) -> (Vec<ParsedGrokSession>, Option<PathBuf>) {
        let (grok_home, _, sessions_dir) = self.resolve_dirs(env);
        if env.is_tcc_protected(&grok_home) {
            return (Vec::new(), Some(grok_home));
        }
        if env.is_tcc_protected(&sessions_dir) {
            return (Vec::new(), Some(sessions_dir));
        }
        if !sessions_dir.is_dir() {
            return (Vec::new(), None);
        }

        let mut results = Vec::new();
        let Ok(cwd_entries) = fs::read_dir(&sessions_dir) else {
            return (results, None);
        };
        for cwd_entry in cwd_entries.flatten() {
            if !cwd_entry.file_type().is_ok_and(|ft| ft.is_dir()) {
                continue;
            }
            let encoded_cwd = cwd_entry.file_name().to_string_lossy().into_owned();
            let Ok(sess_entries) = fs::read_dir(cwd_entry.path()) else {
                continue;
            };
            for sess_entry in sess_entries.flatten() {
                if !sess_entry.file_type().is_ok_and(|ft| ft.is_dir()) {
                    continue;
                }
                if let Some(parsed) =
                    parse_grok_session_dir(&sess_entry.path(), &encoded_cwd, opts)
                {
                    if !parsed.turns.is_empty() {
                        results.push(parsed);
                    }
                }
            }
        }
        (results, None)
    }
}

#[derive(Debug, Clone)]
struct ParsedGrokSession {
    session_id: String,
    cwd: Option<String>,
    title: String,
    turns: Vec<ExportedTurn>,
    models_used: Vec<String>,
    first_timestamp: String,
    last_timestamp: String,
    source_path: PathBuf,
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn decode_url_encoded_cwd(raw_dir_name: &str) -> Option<String> {
    let bytes = raw_dir_name.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = hex_val(bytes[i + 1])?;
            let lo = hex_val(bytes[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    let decoded = String::from_utf8(out).ok()?;
    let is_windows_drive = decoded.len() >= 3
        && decoded.as_bytes()[0].is_ascii_alphabetic()
        && decoded.as_bytes()[1] == b':'
        && matches!(decoded.as_bytes()[2], b'/' | b'\\');
    if decoded.starts_with('/') || is_windows_drive {
        Some(decoded)
    } else {
        None
    }
}

fn read_jsonl_objects(path: &Path) -> Vec<Value> {
    if !path.is_file() {
        return Vec::new();
    }
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    parse_jsonl_values(&raw)
        .into_iter()
        .filter(Value::is_object)
        .collect()
}

fn parse_grok_session_dir(
    session_dir: &Path,
    encoded_cwd_dir_name: &str,
    opts: &ExportOptions,
) -> Option<ParsedGrokSession> {
    let fallback_id = session_dir
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "session".to_string());
    let summary_path = session_dir.join("summary.json");
    let chat_history_path = session_dir.join("chat_history.jsonl");
    let updates_path = session_dir.join("updates.jsonl");

    if !summary_path.is_file() && !chat_history_path.is_file() && !updates_path.is_file() {
        return None;
    }

    let mut session_id = fallback_id;
    let mut cwd = decode_url_encoded_cwd(encoded_cwd_dir_name);
    let mut explicit_title: Option<String> = None;
    let mut meta_model: Option<String> = None;
    let mut meta_created: Option<String> = None;
    let mut meta_updated: Option<String> = None;

    if summary_path.is_file() {
        if let Ok(raw) = fs::read_to_string(&summary_path) {
            if let Ok(Value::Object(sum)) = serde_json::from_str::<Value>(&raw) {
                if let Some(s) = sum
                    .get("id")
                    .or_else(|| sum.get("session_id"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    session_id = s.to_string();
                }
                if let Some(s) = sum
                    .get("title")
                    .or_else(|| sum.get("summary"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    explicit_title = Some(s.to_string());
                }
                if let Some(s) = sum
                    .get("cwd")
                    .or_else(|| sum.get("working_dir"))
                    .or_else(|| sum.get("workspace"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    cwd = Some(s.to_string());
                }
                if let Some(s) = sum
                    .get("model")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    meta_model = Some(s.to_string());
                }
                meta_created = sum
                    .get("created_at")
                    .or_else(|| sum.get("createdAt"))
                    .and_then(normalize_timestamp);
                meta_updated = sum
                    .get("updated_at")
                    .or_else(|| sum.get("updatedAt"))
                    .and_then(normalize_timestamp);
            }
        }
    }

    let chat_records = read_jsonl_objects(&chat_history_path);
    let update_records = read_jsonl_objects(&updates_path);
    for upd in &update_records {
        if let Some(obj) = upd.as_object() {
            if explicit_title.is_none() {
                if let Some(t) = obj
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    explicit_title = Some(t.to_string());
                }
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
        }
    }

    let primary_built = build_turns_from_generic_records(HarnessId::Grok, &chat_records, opts);
    let built = if !primary_built.turns.is_empty() {
        primary_built
    } else {
        build_turns_from_generic_records(HarnessId::Grok, &update_records, opts)
    };

    let mut models_set: BTreeSet<String> = built.models_used.into_iter().collect();
    if let Some(m) = meta_model {
        models_set.insert(m);
    }

    let stat_target = if chat_history_path.is_file() {
        chat_history_path
    } else if updates_path.is_file() {
        updates_path
    } else {
        summary_path
    };
    let mtime_iso = safe_stat_mtime_iso(&stat_target);

    Some(ParsedGrokSession {
        title: derive_session_title(
            &[explicit_title.as_deref(), built.first_user_text.as_deref()],
            "Grok Build",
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
impl HarnessAdapter for GrokAdapter {
    fn id(&self) -> HarnessId {
        HarnessId::Grok
    }

    fn display_name(&self) -> &'static str {
        "Grok Build"
    }

    async fn detect(&self, env: &AdapterEnv) -> AdapterResult<HarnessDetection> {
        let (grok_home, config_path, sessions_dir) = self.resolve_dirs(env);
        if !env.is_tcc_protected(&sessions_dir) && sessions_dir.exists() {
            return Ok(HarnessDetection {
                harness: self.id(),
                display_name: self.display_name().to_string(),
                detected: true,
                data_dir: Some(sessions_dir),
                details: None,
            });
        }
        if !env.is_tcc_protected(&config_path) && config_path.exists() {
            return Ok(HarnessDetection {
                harness: self.id(),
                display_name: self.display_name().to_string(),
                detected: true,
                data_dir: Some(grok_home),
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
            tags: vec!["grok".to_string()],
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
            Some("grok"),
        )
    }
}
