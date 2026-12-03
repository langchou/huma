//! Tier 2 Adapter #3: WorkBuddy / OpenAI Agents SDK JSONL Family (`workbuddy-ai`, `codebuddy`).
//!
//! Config-driven shared family built on `tier2::workbuddy`'s transcript parser and path encoder:
//! - `workbuddy-ai` (`~/.workbuddy-ai/projects/`, `WorkBuddy AI.app`, isolated from `.workbuddy`)
//! - `codebuddy` (`$CODEBUDDY_CONFIG_DIR` / `~/.codebuddy/projects/`, `codebuddy` CLI, `CodeBuddy.app`)
//! - Reads sibling `.meta.json` (`customTitle`/`title`, `cwd`/`workspacePath`)
//! - Native bidirectional JSONL restore with multi-head `target_conversation_id` coexistence,
//!   collision guard, and `RestoreMode::Handoff` fallback

use crate::error::{AdapterError, AdapterResult};
use crate::generic::handoff::{create_handoff_restore, materialize_handoff_bundle};
use crate::generic::jsonl_driver::should_skip_by_mtime;
use crate::generic::utils::{
    atomic_write_file, derive_session_title, filter_turns_since_step, find_binary, find_mac_app,
    is_valid_uuid, now_iso, parse_timestamp_ms, paths_match_project, resolve_path_lexical,
    safe_stat_mtime_iso, safe_stat_mtime_ms, sanitize_safe_id, shell_quote_double,
    synthesize_markdown_context, walk_files,
};
use crate::tier2::workbuddy::{
    encode_workbuddy_project_path, parse_workbuddy_session_file, ParsedWorkBuddyTranscript,
};
use crate::types::{
    AdapterEnv, ExportOptions, ExportedSession, HarnessAdapter, HarnessDetection,
    HydratedHeadSnapshot, ListFilter, LiveSessionSummary, RestoreMode, RestoreOptions,
    RestoreResult,
};
use huma_core::ids::HarnessId;
use huma_core::model::TurnRole;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkBuddyFamilyKind {
    WorkbuddyAi,
    Codebuddy,
}

#[derive(Debug, Clone)]
pub struct WorkBuddyFamilyAdapter {
    pub kind: WorkBuddyFamilyKind,
    pub root_dir_override: Option<PathBuf>,
    pub default_env: Option<AdapterEnv>,
}

impl WorkBuddyFamilyAdapter {
    pub fn workbuddy_ai() -> Self {
        Self {
            kind: WorkBuddyFamilyKind::WorkbuddyAi,
            root_dir_override: None,
            default_env: None,
        }
    }

    pub fn codebuddy() -> Self {
        Self {
            kind: WorkBuddyFamilyKind::Codebuddy,
            root_dir_override: None,
            default_env: None,
        }
    }

    pub fn with_env(mut self, env: AdapterEnv) -> Self {
        self.default_env = Some(env);
        self
    }

    pub fn with_dir(mut self, root_dir: PathBuf) -> Self {
        self.root_dir_override = Some(root_dir);
        self
    }

    fn effective_env(&self, override_env: Option<&AdapterEnv>) -> AdapterEnv {
        override_env
            .cloned()
            .or_else(|| self.default_env.clone())
            .unwrap_or_else(AdapterEnv::current)
    }

    fn host_kind(&self) -> &'static str {
        match self.kind {
            WorkBuddyFamilyKind::WorkbuddyAi => "workbuddy-ai",
            WorkBuddyFamilyKind::Codebuddy => "codebuddy",
        }
    }

    fn cli_command(&self) -> Option<&'static str> {
        match self.kind {
            WorkBuddyFamilyKind::WorkbuddyAi => None,
            WorkBuddyFamilyKind::Codebuddy => Some("codebuddy"),
        }
    }

    fn bin_name(&self) -> Option<&'static str> {
        match self.kind {
            WorkBuddyFamilyKind::WorkbuddyAi => None,
            WorkBuddyFamilyKind::Codebuddy => Some("codebuddy"),
        }
    }

    fn mac_apps(&self) -> &'static [&'static str] {
        match self.kind {
            WorkBuddyFamilyKind::WorkbuddyAi => &["WorkBuddy AI.app"],
            WorkBuddyFamilyKind::Codebuddy => &["CodeBuddy.app"],
        }
    }

    /// Returns `(root_dir, projects_dir)`.
    pub fn resolve_dirs(&self, env: &AdapterEnv) -> (PathBuf, PathBuf) {
        let root_dir = if let Some(ref custom) = self.root_dir_override {
            custom.clone()
        } else {
            match self.kind {
                WorkBuddyFamilyKind::Codebuddy => {
                    if let Some(env_dir) = env.env_var("CODEBUDDY_CONFIG_DIR") {
                        resolve_path_lexical(env, env_dir)
                    } else {
                        env.home_dir.join(".codebuddy")
                    }
                }
                WorkBuddyFamilyKind::WorkbuddyAi => {
                    if let Some(env_dir) = env.env_var("WORKBUDDY_AI_CONFIG_DIR") {
                        resolve_path_lexical(env, env_dir)
                    } else {
                        env.home_dir.join(".workbuddy-ai")
                    }
                }
            }
        };
        let projects_dir = root_dir.join("projects");
        (root_dir, projects_dir)
    }

    fn find_session_files(&self, env: &AdapterEnv) -> Vec<PathBuf> {
        let (root_dir, projects_dir) = self.resolve_dirs(env);
        if env.is_tcc_protected(&root_dir)
            || env.is_tcc_protected(&projects_dir)
            || !projects_dir.is_dir()
        {
            return Vec::new();
        }
        walk_files(&projects_dir, 8, |_, name| {
            name.ends_with(".jsonl") && !name.ends_with(".file-rollback.jsonl")
        })
    }

    fn parse_retagged(
        &self,
        file_path: &Path,
        opts: &ExportOptions,
    ) -> AdapterResult<(ParsedWorkBuddyTranscript, String)> {
        let mut parsed = parse_workbuddy_session_file(file_path, opts)?;
        let (meta_title, meta_cwd) = read_sibling_meta(file_path);
        if parsed.cwd.is_none() {
            parsed.cwd = meta_cwd;
        }
        let first_user = parsed
            .turns
            .iter()
            .find(|t| t.role == TurnRole::User)
            .map(|t| t.content.as_str());
        let title = derive_session_title(
            &[meta_title.as_deref(), parsed.ai_title.as_deref(), first_user],
            self.display_name(),
            &parsed.session_id,
        );
        Ok((parsed, title))
    }
}

fn read_sibling_meta(file_path: &Path) -> (Option<String>, Option<String>) {
    let Some(stem) = file_path.file_stem().and_then(|s| s.to_str()) else {
        return (None, None);
    };
    let meta_path = file_path.with_file_name(format!("{stem}.meta.json"));
    if !meta_path.is_file() {
        return (None, None);
    }
    let Ok(raw) = fs::read_to_string(&meta_path) else {
        return (None, None);
    };
    let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&raw) else {
        return (None, None);
    };
    let title = obj
        .get("customTitle")
        .or_else(|| obj.get("title"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let cwd = obj
        .get("cwd")
        .or_else(|| obj.get("workspacePath"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    (title, cwd)
}

fn write_workbuddy_family_jsonl(
    target_file: &Path,
    session_id: &str,
    target_cwd_str: &str,
    host_kind: &str,
    snapshot: &HydratedHeadSnapshot,
) -> AdapterResult<()> {
    let created_at_ms = parse_timestamp_ms(&snapshot.session.created_at)
        .unwrap_or_else(|| chrono::Utc::now().timestamp_millis());
    let mut lines: Vec<String> = Vec::new();

    lines.push(serde_json::to_string(&json!({
        "type": "session-meta",
        "id": Uuid::new_v4().to_string(),
        "sessionId": session_id,
        "timestamp": created_at_ms,
        "meta": { "codebuddy.ai/hostKind": host_kind },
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
    for turn in &snapshot.turns {
        if !matches!(turn.role, TurnRole::User | TurnRole::Assistant) {
            continue;
        }
        let ts_ms = parse_timestamp_ms(&turn.created_at)
            .unwrap_or_else(|| chrono::Utc::now().timestamp_millis());
        let id = Uuid::new_v4().to_string();

        if turn.role == TurnRole::User {
            let mut rec = Map::new();
            rec.insert("id".into(), Value::String(id.clone()));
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
            rec.insert("sessionId".into(), Value::String(session_id.to_string()));
            rec.insert("cwd".into(), Value::String(target_cwd_str.to_string()));
            lines.push(serde_json::to_string(&Value::Object(rec))?);
            prev_id = Some(id);
            continue;
        }

        if let Some(ref thinking) = turn.thinking {
            if !thinking.trim().is_empty() {
                let r_id = Uuid::new_v4().to_string();
                let mut rec = Map::new();
                rec.insert("id".into(), Value::String(r_id.clone()));
                if let Some(ref pid) = prev_id {
                    rec.insert("parentId".into(), Value::String(pid.clone()));
                }
                rec.insert("timestamp".into(), json!(ts_ms));
                rec.insert("type".into(), Value::String("reasoning".into()));
                rec.insert("content".into(), json!([]));
                rec.insert(
                    "rawContent".into(),
                    json!([{ "type": "reasoning_text", "text": thinking }]),
                );
                if let Some(ref m) = turn.model {
                    rec.insert("providerData".into(), json!({ "model": m }));
                }
                rec.insert("sessionId".into(), Value::String(session_id.to_string()));
                rec.insert("cwd".into(), Value::String(target_cwd_str.to_string()));
                lines.push(serde_json::to_string(&Value::Object(rec))?);
                prev_id = Some(r_id);
            }
        }

        let mut rec = Map::new();
        rec.insert("id".into(), Value::String(id.clone()));
        if let Some(ref pid) = prev_id {
            rec.insert("parentId".into(), Value::String(pid.clone()));
        }
        rec.insert("timestamp".into(), json!(ts_ms));
        rec.insert("type".into(), Value::String("message".into()));
        rec.insert("role".into(), Value::String("assistant".into()));
        rec.insert(
            "content".into(),
            json!([{ "type": "output_text", "text": turn.content }]),
        );
        if let Some(ref m) = turn.model {
            rec.insert("providerData".into(), json!({ "model": m }));
        }
        rec.insert("sessionId".into(), Value::String(session_id.to_string()));
        rec.insert("cwd".into(), Value::String(target_cwd_str.to_string()));
        lines.push(serde_json::to_string(&Value::Object(rec))?);
        prev_id = Some(id);
    }

    let mut body = lines.join("\n");
    body.push('\n');
    atomic_write_file(target_file, body.as_bytes())
}

#[async_trait::async_trait]
impl HarnessAdapter for WorkBuddyFamilyAdapter {
    fn id(&self) -> HarnessId {
        match self.kind {
            WorkBuddyFamilyKind::WorkbuddyAi => HarnessId::WorkbuddyAi,
            WorkBuddyFamilyKind::Codebuddy => HarnessId::Codebuddy,
        }
    }

    fn display_name(&self) -> &'static str {
        match self.kind {
            WorkBuddyFamilyKind::WorkbuddyAi => "WorkBuddy AI",
            WorkBuddyFamilyKind::Codebuddy => "CodeBuddy",
        }
    }

    async fn detect(&self, env: &AdapterEnv) -> AdapterResult<HarnessDetection> {
        let (root_dir, projects_dir) = self.resolve_dirs(env);
        if !env.is_tcc_protected(&projects_dir) && projects_dir.exists() {
            return Ok(HarnessDetection {
                harness: self.id(),
                display_name: self.display_name().to_string(),
                detected: true,
                data_dir: Some(projects_dir),
                details: None,
            });
        }
        if !env.is_tcc_protected(&root_dir) && root_dir.exists() {
            return Ok(HarnessDetection {
                harness: self.id(),
                display_name: self.display_name().to_string(),
                detected: true,
                data_dir: Some(root_dir),
                details: None,
            });
        }
        if let Some(bin_name) = self.bin_name() {
            if let Some(bin) = find_binary(bin_name, env) {
                return Ok(HarnessDetection {
                    harness: self.id(),
                    display_name: self.display_name().to_string(),
                    detected: true,
                    data_dir: Some(bin),
                    details: None,
                });
            }
        }
        if let Some(app) = find_mac_app(self.mac_apps(), env) {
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
        let default_opts = ExportOptions {
            env: Some(env.clone()),
            include_tool_results: false,
            include_system_messages: false,
            include_native_mirror: false,
            include_full_transcript: false,
            since_step_index: None,
        };

        let mut by_id: HashMap<String, LiveSessionSummary> = HashMap::new();
        for file_path in self.find_session_files(&env) {
            if should_skip_by_mtime(&file_path, filter.modified_after_ms) {
                continue;
            }
            let Ok((parsed, title)) = self.parse_retagged(&file_path, &default_opts) else {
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

            let updated_at = parsed
                .last_timestamp
                .unwrap_or_else(|| safe_stat_mtime_iso(&file_path));
            let updated_mtime_ms =
                parse_timestamp_ms(&updated_at).or_else(|| safe_stat_mtime_ms(&file_path));
            let summary = LiveSessionSummary {
                harness: self.id(),
                conversation_id: parsed.session_id.clone(),
                title,
                workspace_paths: parsed.cwd.iter().cloned().collect(),
                project_path: parsed.cwd,
                updated_at,
                updated_mtime_ms,
                step_count: Some(parsed.turns.len() as u64),
                status: None,
                harness_project_id: None,
                parent_conversation_id: None,
                has_transcript: true,
                has_native_store: false,
            };

            let replace = match by_id.get(&summary.conversation_id) {
                None => true,
                Some(prev) => summary.updated_at > prev.updated_at,
            };
            if replace {
                by_id.insert(summary.conversation_id.clone(), summary);
            }
        }

        let mut summaries: Vec<LiveSessionSummary> = by_id.into_values().collect();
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
        let (root_dir, projects_dir) = self.resolve_dirs(&env);
        if env.is_tcc_protected(&root_dir) {
            return Err(AdapterError::TccProtectedPath {
                path: root_dir.display().to_string(),
            });
        }
        if env.is_tcc_protected(&projects_dir) {
            return Err(AdapterError::TccProtectedPath {
                path: projects_dir.display().to_string(),
            });
        }

        let mut matched: Option<(ParsedWorkBuddyTranscript, String)> = None;
        for file_path in self.find_session_files(&env) {
            let Ok((parsed, title)) = self.parse_retagged(&file_path, opts) else {
                continue;
            };
            let stem = file_path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            if parsed.session_id == conversation_id || stem == conversation_id {
                matched = Some((parsed, title));
                break;
            }
        }

        let Some((m, title)) = matched else {
            return Err(AdapterError::ConversationNotFound {
                harness: self.id(),
                conversation_id: conversation_id.to_string(),
            });
        };

        let turns = filter_turns_since_step(m.turns, opts.since_step_index);
        let context_md = synthesize_markdown_context(
            self.id(),
            &title,
            &m.session_id,
            m.cwd.as_deref(),
            &m.models_used,
            &turns,
        );
        let created_at = m.first_timestamp.unwrap_or_else(now_iso);
        let updated_at = m
            .last_timestamp
            .unwrap_or_else(|| safe_stat_mtime_iso(&m.file_path));
        let metadata = if m.models_used.is_empty() {
            None
        } else {
            Some(json!({ "modelsUsed": m.models_used }))
        };

        Ok(ExportedSession {
            harness: self.id(),
            conversation_id: m.session_id,
            title,
            workspace_paths: m.cwd.iter().cloned().collect(),
            project_path: m.cwd,
            code_commit_sha: None,
            code_branch: None,
            tags: vec![self.id().as_str().to_string()],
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

        if opts.mode == RestoreMode::Handoff || opts.dry_run {
            return create_handoff_restore(
                self.id(),
                self.display_name(),
                snapshot,
                &effective_opts,
                None::<fn(&Path, &Path) -> String>,
                self.cli_command(),
            );
        }

        let (root_dir, projects_dir) = self.resolve_dirs(&env);
        if env.is_tcc_protected(&root_dir) {
            return Err(AdapterError::TccProtectedPath {
                path: root_dir.display().to_string(),
            });
        }
        if env.is_tcc_protected(&projects_dir) {
            return Err(AdapterError::TccProtectedPath {
                path: projects_dir.display().to_string(),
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
            if snapshot.head.harness == self.id() {
                if let Some(cid) = candidate.filter(|c| is_valid_uuid(c)) {
                    cid.trim().to_string()
                } else {
                    Uuid::new_v4().to_string()
                }
            } else {
                Uuid::new_v4().to_string()
            }
        };

        let target_file = projects_dir
            .join(encode_workbuddy_project_path(&env, &target_cwd))
            .join(format!("{session_id}.jsonl"));

        if target_file.is_file() && !opts.force {
            return Err(AdapterError::RestoreFailed {
                harness: self.id(),
                message: format!(
                    "{} session file already exists at \"{}\". Pass force to overwrite it safely.",
                    self.display_name(),
                    target_file.display()
                ),
            });
        }

        write_workbuddy_family_jsonl(
            &target_file,
            &session_id,
            &target_cwd_str,
            self.host_kind(),
            snapshot,
        )?;

        let launch_command = if let Some(cli) = self.cli_command() {
            format!(
                "cd {} && {cli} --resume {session_id}",
                shell_quote_double(&target_cwd_str)
            )
        } else {
            format!(
                "Open {} in {} to continue session {session_id}.",
                self.display_name(),
                target_cwd_str
            )
        };
        let instructions = format!(
            "Wrote native {} transcript ({} turn(s)) to: {}\nContinue with: {launch_command}",
            self.display_name(),
            snapshot.turns.len(),
            target_file.display()
        );

        Ok(RestoreResult {
            harness: self.id(),
            mode: RestoreMode::Native,
            conversation_id: Some(session_id),
            native_path: Some(target_file),
            backup_path: None,
            handoff_path: Some(handoff_bundle.handoff_path),
            launch_command: Some(launch_command),
            instructions,
            warnings: Vec::new(),
        })
    }
}
