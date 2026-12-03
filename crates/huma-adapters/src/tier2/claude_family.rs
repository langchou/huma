//! Tier 2 Adapter #4: Claude Code JSONL Transcript Family (`claude-desktop`, `qoder`, `qoder-cn`).
//!
//! Config-driven shared family reusing `tier1::claude_code`'s parser and native JSONL writer:
//! - `claude-desktop`: `<AppData>/{Claude,Claude-3p}/local-agent-mode-sessions/**/.claude/projects/**/*.jsonl`
//!   (+ Windows MSIX `Packages/Claude_*/LocalCache/Roaming/Claude`), handoff restore
//! - `qoder`: `$QODER_CONFIG_DIR` / `~/.qoder/projects/**/*.jsonl` (`qodercli`, `Qoder.app`), native JSONL restore
//! - `qoder-cn`: `$QODERCN_CONFIG_DIR` / `~/.qoder-cn/projects/**/*.jsonl` (`qoderclicn`, `Qoder CN.app`), native JSONL restore

use crate::error::{AdapterError, AdapterResult};
use crate::generic::handoff::{create_handoff_restore, materialize_handoff_bundle};
use crate::generic::jsonl_driver::should_skip_by_mtime;
use crate::generic::utils::{
    derive_session_title, filter_turns_since_step, find_binary, find_mac_app, is_valid_uuid,
    now_iso, parse_timestamp_ms, paths_match_project, resolve_app_data_dirs, resolve_path_lexical,
    safe_stat_mtime_iso, safe_stat_mtime_ms, sanitize_safe_id, shell_quote_double,
    synthesize_markdown_context, walk_files,
};
use crate::tier1::claude_code::{
    encode_claude_project_path, parse_claude_session_file, write_claude_native_jsonl,
    ParsedClaudeSession,
};
use crate::types::{
    AdapterEnv, ExportOptions, ExportedSession, HarnessAdapter, HarnessDetection,
    HydratedHeadSnapshot, ListFilter, LiveSessionSummary, RestoreMode, RestoreOptions,
    RestoreResult,
};
use huma_core::ids::HarnessId;
use huma_core::model::TurnRole;
use serde_json::json;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaudeFamilyKind {
    ClaudeDesktop,
    Qoder,
    QoderCn,
}

#[derive(Debug, Clone)]
pub struct ClaudeFamilyAdapter {
    pub kind: ClaudeFamilyKind,
    pub root_dir_override: Option<PathBuf>,
    pub default_env: Option<AdapterEnv>,
}

impl ClaudeFamilyAdapter {
    pub fn claude_desktop() -> Self {
        Self {
            kind: ClaudeFamilyKind::ClaudeDesktop,
            root_dir_override: None,
            default_env: None,
        }
    }

    pub fn qoder() -> Self {
        Self {
            kind: ClaudeFamilyKind::Qoder,
            root_dir_override: None,
            default_env: None,
        }
    }

    pub fn qoder_cn() -> Self {
        Self {
            kind: ClaudeFamilyKind::QoderCn,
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

    fn cli_command(&self) -> Option<&'static str> {
        match self.kind {
            ClaudeFamilyKind::ClaudeDesktop => None,
            ClaudeFamilyKind::Qoder => Some("qodercli"),
            ClaudeFamilyKind::QoderCn => Some("qoderclicn"),
        }
    }

    fn resolve_claude_desktop_app_dirs(&self, env: &AdapterEnv) -> Vec<PathBuf> {
        if let Some(ref custom) = self.root_dir_override {
            return vec![custom.clone()];
        }
        if let Some(env_dir) = env.env_var("CLAUDE_DESKTOP_DIR") {
            return vec![resolve_path_lexical(env, env_dir)];
        }
        let mut dirs = resolve_app_data_dirs(env, &["Claude", "Claude-3p"]);
        if env.is_windows {
            let local_app_data = env
                .env_var("LOCALAPPDATA")
                .map(|s| resolve_path_lexical(env, s))
                .unwrap_or_else(|| env.home_dir.join("AppData").join("Local"));
            let packages_dir = local_app_data.join("Packages");
            if !env.is_tcc_protected(&packages_dir) && packages_dir.is_dir() {
                if let Ok(entries) = fs::read_dir(&packages_dir) {
                    for entry in entries.flatten() {
                        if let Ok(ft) = entry.file_type() {
                            if ft.is_dir() {
                                let name = entry.file_name().to_string_lossy().into_owned();
                                if name.starts_with("Claude_") {
                                    dirs.push(
                                        entry
                                            .path()
                                            .join("LocalCache")
                                            .join("Roaming")
                                            .join("Claude"),
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
        dirs
    }

    fn resolve_qoder_dirs(&self, env: &AdapterEnv) -> (PathBuf, PathBuf) {
        let root_dir = if let Some(ref custom) = self.root_dir_override {
            custom.clone()
        } else {
            match self.kind {
                ClaudeFamilyKind::Qoder => env
                    .env_var("QODER_CONFIG_DIR")
                    .map(|s| resolve_path_lexical(env, s))
                    .unwrap_or_else(|| env.home_dir.join(".qoder")),
                ClaudeFamilyKind::QoderCn => env
                    .env_var("QODERCN_CONFIG_DIR")
                    .map(|s| resolve_path_lexical(env, s))
                    .unwrap_or_else(|| env.home_dir.join(".qoder-cn")),
                ClaudeFamilyKind::ClaudeDesktop => env.home_dir.join(".claude"),
            }
        };
        let projects_dir = root_dir.join("projects");
        (root_dir, projects_dir)
    }

    fn native_restore_projects_dir(&self, env: &AdapterEnv) -> Option<(PathBuf, PathBuf)> {
        match self.kind {
            ClaudeFamilyKind::ClaudeDesktop => None,
            ClaudeFamilyKind::Qoder | ClaudeFamilyKind::QoderCn => {
                Some(self.resolve_qoder_dirs(env))
            }
        }
    }

    /// Discovers session JSONL files and tracks any TCC-protected root encountered (zero syscalls on TCC).
    fn discover_session_files(&self, env: &AdapterEnv) -> (Vec<PathBuf>, Option<PathBuf>) {
        let mut files = Vec::new();
        let mut tcc_blocked: Option<PathBuf> = None;

        match self.kind {
            ClaudeFamilyKind::ClaudeDesktop => {
                for app_dir in self.resolve_claude_desktop_app_dirs(env) {
                    let sessions_root = app_dir.join("local-agent-mode-sessions");
                    if env.is_tcc_protected(&app_dir) || env.is_tcc_protected(&sessions_root) {
                        tcc_blocked.get_or_insert(sessions_root);
                        continue;
                    }
                    if !sessions_root.is_dir() {
                        continue;
                    }
                    let found = walk_files(&sessions_root, 9, |abs_path, name| {
                        name.ends_with(".jsonl")
                            && abs_path
                                .to_string_lossy()
                                .replace('\\', "/")
                                .contains("/.claude/projects/")
                    });
                    files.extend(found);
                }
            }
            ClaudeFamilyKind::Qoder | ClaudeFamilyKind::QoderCn => {
                let (root_dir, projects_dir) = self.resolve_qoder_dirs(env);
                if env.is_tcc_protected(&root_dir) {
                    tcc_blocked = Some(root_dir);
                } else if env.is_tcc_protected(&projects_dir) {
                    tcc_blocked = Some(projects_dir);
                } else if projects_dir.is_dir() {
                    files.extend(walk_files(&projects_dir, 5, |_, name| {
                        name.ends_with(".jsonl")
                    }));
                }
            }
        }

        files.sort();
        (files, tcc_blocked)
    }

    fn parse_retagged(
        &self,
        file_path: &Path,
        opts: &ExportOptions,
    ) -> AdapterResult<ParsedClaudeSession> {
        let mut parsed = parse_claude_session_file(file_path, opts)?;
        if parsed.title.starts_with("Claude Code Session ") {
            let first_user = parsed
                .turns
                .iter()
                .find(|t| t.role == TurnRole::User)
                .map(|t| t.content.as_str());
            parsed.title =
                derive_session_title(&[first_user], self.display_name(), &parsed.session_id);
        }
        Ok(parsed)
    }
}

#[async_trait::async_trait]
impl HarnessAdapter for ClaudeFamilyAdapter {
    fn id(&self) -> HarnessId {
        match self.kind {
            ClaudeFamilyKind::ClaudeDesktop => HarnessId::ClaudeDesktop,
            ClaudeFamilyKind::Qoder => HarnessId::Qoder,
            ClaudeFamilyKind::QoderCn => HarnessId::QoderCn,
        }
    }

    fn display_name(&self) -> &'static str {
        match self.kind {
            ClaudeFamilyKind::ClaudeDesktop => "Claude Desktop",
            ClaudeFamilyKind::Qoder => "Qoder",
            ClaudeFamilyKind::QoderCn => "Qoder CN",
        }
    }

    async fn detect(&self, env: &AdapterEnv) -> AdapterResult<HarnessDetection> {
        match self.kind {
            ClaudeFamilyKind::ClaudeDesktop => {
                let app_dirs = self.resolve_claude_desktop_app_dirs(env);
                for app_dir in &app_dirs {
                    let local_sessions = app_dir.join("local-agent-mode-sessions");
                    if !env.is_tcc_protected(&local_sessions) && local_sessions.exists() {
                        return Ok(HarnessDetection {
                            harness: self.id(),
                            display_name: self.display_name().to_string(),
                            detected: true,
                            data_dir: Some(local_sessions),
                            details: None,
                        });
                    }
                }
                for app_dir in &app_dirs {
                    if env.is_tcc_protected(app_dir) {
                        continue;
                    }
                    if app_dir.join("claude_desktop_config.json").exists()
                        || app_dir.join("config.json").exists()
                    {
                        return Ok(HarnessDetection {
                            harness: self.id(),
                            display_name: self.display_name().to_string(),
                            detected: true,
                            data_dir: Some(app_dir.clone()),
                            details: None,
                        });
                    }
                }
                if let Some(mac_app) = find_mac_app(&["Claude.app"], env) {
                    let existing_dir = app_dirs
                        .into_iter()
                        .find(|d| !env.is_tcc_protected(d) && d.exists());
                    return Ok(HarnessDetection {
                        harness: self.id(),
                        display_name: self.display_name().to_string(),
                        detected: true,
                        data_dir: Some(existing_dir.unwrap_or(mac_app)),
                        details: None,
                    });
                }
            }
            ClaudeFamilyKind::Qoder | ClaudeFamilyKind::QoderCn => {
                let (root_dir, projects_dir) = self.resolve_qoder_dirs(env);
                if !env.is_tcc_protected(&projects_dir) && projects_dir.exists() {
                    return Ok(HarnessDetection {
                        harness: self.id(),
                        display_name: self.display_name().to_string(),
                        detected: true,
                        data_dir: Some(projects_dir),
                        details: None,
                    });
                }
                let (bin_name, app_name) = match self.kind {
                    ClaudeFamilyKind::Qoder => ("qodercli", "Qoder.app"),
                    ClaudeFamilyKind::QoderCn => ("qoderclicn", "Qoder CN.app"),
                    ClaudeFamilyKind::ClaudeDesktop => unreachable!(),
                };
                if let Some(bin) = find_binary(bin_name, env) {
                    let data = if !env.is_tcc_protected(&root_dir) && root_dir.exists() {
                        root_dir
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
                if let Some(mac_app) = find_mac_app(&[app_name], env) {
                    let data = if !env.is_tcc_protected(&root_dir) && root_dir.exists() {
                        root_dir
                    } else {
                        mac_app
                    };
                    return Ok(HarnessDetection {
                        harness: self.id(),
                        display_name: self.display_name().to_string(),
                        detected: true,
                        data_dir: Some(data),
                        details: None,
                    });
                }
            }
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

        let (files, _) = self.discover_session_files(&env);
        let mut by_id: HashMap<String, LiveSessionSummary> = HashMap::new();

        for file_path in files {
            if should_skip_by_mtime(&file_path, filter.modified_after_ms) {
                continue;
            }
            let Ok(parsed) = self.parse_retagged(&file_path, &default_opts) else {
                continue;
            };
            if parsed.is_sidechain_file && !filter.include_subagents {
                continue;
            }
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
                title: parsed.title,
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
        let (files, tcc_blocked) = self.discover_session_files(&env);

        let mut matched: Option<ParsedClaudeSession> = None;
        for file_path in files {
            let Ok(parsed) = self.parse_retagged(&file_path, opts) else {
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
            title: m.title,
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

        let Some((root_dir, projects_dir)) = self.native_restore_projects_dir(&env) else {
            return create_handoff_restore(
                self.id(),
                self.display_name(),
                snapshot,
                &effective_opts,
                None::<fn(&Path, &Path) -> String>,
                self.cli_command(),
            );
        };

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
            .join(encode_claude_project_path(&env, &target_cwd))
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

        write_claude_native_jsonl(&target_file, &session_id, &target_cwd_str, snapshot)?;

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
