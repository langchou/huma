//! Tier 2 Adapter #7: `droid` (Factory Droid CLI).
//!
//! Features:
//! - Honors `FACTORY_HOME_OVERRIDE` (`<override>/.factory/sessions`) or defaults to `~/.factory/sessions`
//! - Parses `.jsonl` sessions alongside sibling `.settings.json` (`model`, `sessionTitle`/`title`, `cwd`)
//! - Hermetic binary detection (`droid`) and `RestoreMode::Handoff`
//! - Pure-lexical macOS TCC zero-syscall protection

use crate::error::{AdapterError, AdapterResult};
use crate::generic::handoff::create_handoff_restore;
use crate::generic::jsonl_driver::should_skip_by_mtime;
use crate::generic::message_parser::build_turns_from_generic_records;
use crate::generic::utils::{
    derive_session_title, filter_turns_since_step, find_binary, normalize_timestamp,
    parse_timestamp_ms, paths_match_project, resolve_path_lexical, safe_stat_mtime_iso,
    safe_stat_mtime_ms, synthesize_markdown_context, walk_files,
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
pub struct DroidAdapter {
    pub factory_dir_override: Option<PathBuf>,
    pub default_env: Option<AdapterEnv>,
}

impl DroidAdapter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_env(env: AdapterEnv) -> Self {
        Self {
            factory_dir_override: None,
            default_env: Some(env),
        }
    }

    pub fn with_dir(factory_dir: PathBuf) -> Self {
        Self {
            factory_dir_override: Some(factory_dir),
            default_env: None,
        }
    }

    fn effective_env(&self, override_env: Option<&AdapterEnv>) -> AdapterEnv {
        override_env
            .cloned()
            .or_else(|| self.default_env.clone())
            .unwrap_or_else(AdapterEnv::current)
    }

    /// Returns `(factory_dir, sessions_dir)`.
    pub fn resolve_dirs(&self, env: &AdapterEnv) -> (PathBuf, PathBuf) {
        let factory_dir = if let Some(ref custom) = self.factory_dir_override {
            custom.clone()
        } else if let Some(override_home) = env.env_var("FACTORY_HOME_OVERRIDE") {
            resolve_path_lexical(env, override_home).join(".factory")
        } else {
            env.home_dir.join(".factory")
        };
        let sessions_dir = factory_dir.join("sessions");
        (factory_dir, sessions_dir)
    }

    fn find_files(&self, env: &AdapterEnv) -> (Vec<PathBuf>, Option<PathBuf>) {
        let (factory_dir, sessions_dir) = self.resolve_dirs(env);
        if env.is_tcc_protected(&factory_dir) {
            return (Vec::new(), Some(factory_dir));
        }
        if env.is_tcc_protected(&sessions_dir) {
            return (Vec::new(), Some(sessions_dir));
        }
        if !sessions_dir.is_dir() {
            return (Vec::new(), None);
        }
        let files = walk_files(&sessions_dir, 5, |_, name| name.ends_with(".jsonl"));
        (files, None)
    }
}

#[derive(Debug, Clone)]
struct ParsedDroidSession {
    session_id: String,
    cwd: Option<String>,
    title: String,
    turns: Vec<ExportedTurn>,
    models_used: Vec<String>,
    first_timestamp: String,
    last_timestamp: String,
}

fn parse_droid_session_file(file_path: &Path, opts: &ExportOptions) -> Option<ParsedDroidSession> {
    let raw_text = fs::read_to_string(file_path).ok()?;

    let stem = file_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "session".to_string());
    let mut session_id = stem.clone();
    let mut cwd: Option<String> = None;
    let mut explicit_title: Option<String> = None;
    let mut settings_model: Option<String> = None;
    let mut meta_created: Option<String> = None;

    let settings_path = file_path.with_file_name(format!("{stem}.settings.json"));
    if settings_path.is_file() {
        if let Ok(raw_settings) = fs::read_to_string(&settings_path) {
            if let Ok(Value::Object(settings)) = serde_json::from_str::<Value>(&raw_settings) {
                if let Some(m) = settings
                    .get("model")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    settings_model = Some(m.to_string());
                }
                if let Some(t) = settings
                    .get("sessionTitle")
                    .or_else(|| settings.get("title"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    explicit_title = Some(t.to_string());
                }
                if let Some(c) = settings
                    .get("cwd")
                    .or_else(|| settings.get("workingDirectory"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    cwd = Some(c.to_string());
                }
            }
        }
    }

    let mut records: Vec<Value> = Vec::new();
    for line in raw_text.lines() {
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
        let entry_type = entry.get("type").and_then(Value::as_str).unwrap_or("");
        if entry_type == "session_start" || entry_type == "session" {
            if let Some(id) = entry
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                session_id = id.to_string();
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
            if explicit_title.is_none() {
                if let Some(t) = entry
                    .get("sessionTitle")
                    .or_else(|| entry.get("title"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    explicit_title = Some(t.to_string());
                }
            }
            if meta_created.is_none() {
                meta_created = entry
                    .get("timestamp")
                    .or_else(|| entry.get("createdAt"))
                    .and_then(normalize_timestamp);
            }
            continue;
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
        if entry_type == "title" {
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
        records.push(val);
    }

    let built = build_turns_from_generic_records(HarnessId::Droid, &records, opts);
    let mut models_set: BTreeSet<String> = built.models_used.into_iter().collect();
    if let Some(m) = settings_model {
        models_set.insert(m);
    }
    let mtime_iso = safe_stat_mtime_iso(file_path);

    Some(ParsedDroidSession {
        title: derive_session_title(
            &[explicit_title.as_deref(), built.first_user_text.as_deref()],
            "Droid",
            &session_id,
        ),
        session_id,
        cwd,
        turns: built.turns,
        models_used: models_set.into_iter().collect(),
        first_timestamp: meta_created
            .or(built.first_timestamp)
            .unwrap_or_else(|| mtime_iso.clone()),
        last_timestamp: built.last_timestamp.unwrap_or(mtime_iso),
    })
}

#[async_trait::async_trait]
impl HarnessAdapter for DroidAdapter {
    fn id(&self) -> HarnessId {
        HarnessId::Droid
    }

    fn display_name(&self) -> &'static str {
        "Droid"
    }

    async fn detect(&self, env: &AdapterEnv) -> AdapterResult<HarnessDetection> {
        let (factory_dir, sessions_dir) = self.resolve_dirs(env);
        if !env.is_tcc_protected(&sessions_dir) && sessions_dir.exists() {
            return Ok(HarnessDetection {
                harness: self.id(),
                display_name: self.display_name().to_string(),
                detected: true,
                data_dir: Some(sessions_dir),
                details: None,
            });
        }
        if let Some(bin) = find_binary("droid", env) {
            let data = if !env.is_tcc_protected(&factory_dir) && factory_dir.exists() {
                factory_dir
            } else {
                bin
            };
            return Ok(HarnessDetection {
                harness: self.id(),
                display_name: self.display_name().to_string(),
                detected: true,
                data_dir: Some(data),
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
        let (files, _) = self.find_files(&env);
        let mut summaries = Vec::new();
        for file_path in files {
            if should_skip_by_mtime(&file_path, filter.modified_after_ms) {
                continue;
            }
            let Some(parsed) = parse_droid_session_file(&file_path, &default_opts) else {
                continue;
            };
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
            let updated_mtime_ms =
                parse_timestamp_ms(&parsed.last_timestamp).or_else(|| safe_stat_mtime_ms(&file_path));
            summaries.push(LiveSessionSummary {
                harness: self.id(),
                conversation_id: parsed.session_id,
                title: parsed.title,
                workspace_paths: parsed.cwd.iter().cloned().collect(),
                project_path: parsed.cwd,
                updated_at: parsed.last_timestamp,
                updated_mtime_ms,
                step_count: Some(parsed.turns.len() as u64),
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
        let (files, tcc_blocked) = self.find_files(&env);
        if let Some(blocked) = tcc_blocked {
            return Err(AdapterError::TccProtectedPath {
                path: blocked.display().to_string(),
            });
        }

        let mut matched: Option<ParsedDroidSession> = None;
        for file_path in files {
            let Some(parsed) = parse_droid_session_file(&file_path, opts) else {
                continue;
            };
            let stem = file_path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            if parsed.session_id == conversation_id || stem == conversation_id {
                matched = Some(parsed);
                break;
            }
        }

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
            tags: vec!["droid".to_string()],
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
            Some("droid"),
        )
    }
}
