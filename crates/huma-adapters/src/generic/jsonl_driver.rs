use crate::error::{AdapterError, AdapterResult};
use crate::generic::message_parser::build_turns_from_generic_records;
use crate::generic::utils::{
    atomic_write_file, derive_session_title, filter_turns_since_step, now_iso, parse_timestamp_ms,
    paths_match_project, safe_stat_mtime_iso, safe_stat_mtime_ms, synthesize_markdown_context,
    walk_files,
};
use crate::types::{AdapterEnv, ExportOptions, ExportedSession, ListFilter, LiveSessionSummary};
use huma_core::ids::HarnessId;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

/// Parses a JSONL text stream line-by-line, safely skipping empty or malformed/truncated lines.
pub fn parse_jsonl_values(raw: &str) -> Vec<Value> {
    let mut values = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
            values.push(val);
        }
    }
    values
}

/// Reads and parses a JSONL file from disk, tolerating malformed or partially written lines.
pub fn read_jsonl_file_values(path: &Path) -> AdapterResult<Vec<Value>> {
    let raw = fs::read_to_string(path)?;
    Ok(parse_jsonl_values(&raw))
}

/// Atomically writes JSON records as newline-delimited JSON (`.jsonl`) with trailing newline.
pub fn write_jsonl_records(target_path: &Path, records: &[Value]) -> AdapterResult<()> {
    let mut out = String::new();
    for rec in records {
        let line = serde_json::to_string(rec)?;
        out.push_str(&line);
        out.push('\n');
    }
    atomic_write_file(target_path, out.as_bytes())
}

/// Conservative mtime fast-skip helper: returns `true` when the file's mtime is strictly older
/// than `modified_after_ms` so unchanged sessions can be skipped without parsing.
pub fn should_skip_by_mtime(file_path: &Path, modified_after_ms: Option<i64>) -> bool {
    let Some(cutoff) = modified_after_ms else {
        return false;
    };
    let Some(mtime_ms) = safe_stat_mtime_ms(file_path) else {
        return false;
    };
    mtime_ms < cutoff
}

// ---------------------------------------------------------------------------
// Declarative JsonlSessionDriver (for Tier 1 Group B & Tier 2 Adapters)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct JsonlDriverConfig {
    pub harness: HarnessId,
    pub display_name: &'static str,
    pub max_walk_depth: usize,
    pub file_extension: &'static str,
    pub session_id_keys: Vec<&'static str>,
    pub cwd_keys: Vec<&'static str>,
    pub title_keys: Vec<&'static str>,
}

impl JsonlDriverConfig {
    pub fn standard(harness: HarnessId, display_name: &'static str) -> Self {
        Self {
            harness,
            display_name,
            max_walk_depth: 6,
            file_extension: ".jsonl",
            session_id_keys: vec!["sessionId", "session_id", "conversationId", "id"],
            cwd_keys: vec!["cwd", "workspacePath", "projectRoot", "projectPath", "directory"],
            title_keys: vec!["summary", "title", "name"],
        }
    }
}

#[derive(Debug, Clone)]
pub struct JsonlSessionDriver {
    pub config: JsonlDriverConfig,
}

impl JsonlSessionDriver {
    pub fn new(config: JsonlDriverConfig) -> Self {
        Self { config }
    }

    pub fn discover_files(&self, root_dir: &Path) -> Vec<PathBuf> {
        let ext = self.config.file_extension;
        walk_files(root_dir, self.config.max_walk_depth, |_, name| {
            name.ends_with(ext)
        })
    }

    pub fn parse_file(
        &self,
        file_path: &Path,
        opts: &ExportOptions,
    ) -> AdapterResult<ExportedSession> {
        let records = read_jsonl_file_values(file_path)?;
        let default_id = file_path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "session".to_string());

        let mut session_id = default_id;
        let mut cwd: Option<String> = None;
        let mut explicit_title: Option<String> = None;

        for val in &records {
            let Some(obj) = val.as_object() else {
                continue;
            };
            for key in &self.config.session_id_keys {
                if let Some(s) = obj
                    .get(*key)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    session_id = s.to_string();
                    break;
                }
            }
            if cwd.is_none() {
                for key in &self.config.cwd_keys {
                    if let Some(s) = obj
                        .get(*key)
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        cwd = Some(s.to_string());
                        break;
                    }
                }
            }
            for key in &self.config.title_keys {
                if let Some(s) = obj
                    .get(*key)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    explicit_title = Some(s.to_string());
                    break;
                }
            }
        }

        let parsed = build_turns_from_generic_records(self.config.harness, &records, opts);
        let title = derive_session_title(
            &[explicit_title.as_deref(), parsed.first_user_text.as_deref()],
            self.config.display_name,
            &session_id,
        );
        let turns = filter_turns_since_step(parsed.turns, opts.since_step_index);
        let mtime_iso = safe_stat_mtime_iso(file_path);
        let created_at = parsed.first_timestamp.unwrap_or_else(now_iso);
        let updated_at = parsed.last_timestamp.unwrap_or(mtime_iso);
        let context_md = synthesize_markdown_context(
            self.config.harness,
            &title,
            &session_id,
            cwd.as_deref(),
            &parsed.models_used,
            &turns,
        );
        let metadata = if parsed.models_used.is_empty() {
            None
        } else {
            Some(serde_json::json!({ "modelsUsed": parsed.models_used }))
        };

        Ok(ExportedSession {
            harness: self.config.harness,
            conversation_id: session_id,
            title,
            workspace_paths: cwd.iter().cloned().collect(),
            project_path: cwd,
            code_commit_sha: None,
            code_branch: None,
            tags: vec![self.config.harness.as_str().to_string()],
            created_at,
            updated_at,
            turns,
            artifacts: Vec::new(),
            context_markdown: Some(context_md),
            metadata,
        })
    }

    pub fn list_sessions(
        &self,
        root_dir: &Path,
        env: &AdapterEnv,
        filter: &ListFilter,
    ) -> Vec<LiveSessionSummary> {
        if env.is_tcc_protected(root_dir) {
            return Vec::new();
        }
        let default_opts = ExportOptions {
            env: Some(env.clone()),
            include_tool_results: false,
            include_system_messages: false,
            include_native_mirror: false,
            include_full_transcript: false,
            since_step_index: None,
        };
        let mut summaries = Vec::new();
        for file_path in self.discover_files(root_dir) {
            if should_skip_by_mtime(&file_path, filter.modified_after_ms) {
                continue;
            }
            let Ok(exported) = self.parse_file(&file_path, &default_opts) else {
                continue;
            };
            if exported.turns.is_empty() {
                continue;
            }
            if let Some(ref target_proj) = filter.project_path {
                let Some(ref cand) = exported.project_path else {
                    continue;
                };
                if !paths_match_project(env, cand, target_proj) {
                    continue;
                }
            }
            let updated_mtime_ms =
                parse_timestamp_ms(&exported.updated_at).or_else(|| safe_stat_mtime_ms(&file_path));
            summaries.push(LiveSessionSummary {
                harness: self.config.harness,
                conversation_id: exported.conversation_id,
                title: exported.title,
                project_path: exported.project_path,
                workspace_paths: exported.workspace_paths,
                updated_at: exported.updated_at,
                updated_mtime_ms,
                step_count: Some(exported.turns.len() as u64),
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
        summaries
    }

    pub fn export_session(
        &self,
        root_dir: &Path,
        conversation_id: &str,
        opts: &ExportOptions,
    ) -> AdapterResult<ExportedSession> {
        let env = opts.effective_env();
        if env.is_tcc_protected(root_dir) {
            return Err(AdapterError::TccProtectedPath {
                path: root_dir.display().to_string(),
            });
        }
        for file_path in self.discover_files(root_dir) {
            let Ok(exported) = self.parse_file(&file_path, opts) else {
                continue;
            };
            let stem = file_path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            if exported.conversation_id == conversation_id || stem == conversation_id {
                return Ok(exported);
            }
        }
        Err(AdapterError::ConversationNotFound {
            harness: self.config.harness,
            conversation_id: conversation_id.to_string(),
        })
    }
}
