//! Tier 2 Adapter #5: Pi v3 Tree JSONL Family (`omp`, `stepcode`, `raft`, `cindy`).
//!
//! Config-driven shared family reusing `tier1::pi`'s tree JSONL parser and native multi-branch writer:
//! - `omp` (oh-my-pi): `~/.omp/agent/sessions`, `~/.omp/profiles/*/agent/sessions`, `$XDG_DATA_HOME/omp/sessions`,
//!   `omp` CLI, native tree restore
//! - `stepcode`: `$STEP_CODING_AGENT_DIR` / `~/.stepcode/agent/sessions`, strictly directory-only detection
//!   (guards against Smallstep `step` binary collision!), native tree restore
//! - `raft`: `$SLOCK_HOME` / `~/.slock/agents/*/{.pi-sessions,.builtin-sessions}`, handoff restore
//! - `cindy`: `<AppData>/{Cindy,CindyGlobal}/pi-agent-home/sessions` (`Cindy.app`, `CindyGlobal.app`), handoff restore

use crate::error::{AdapterError, AdapterResult};
use crate::generic::handoff::{create_handoff_restore, materialize_handoff_bundle};
use crate::generic::jsonl_driver::should_skip_by_mtime;
use crate::generic::utils::{
    derive_session_title, filter_turns_since_step, find_binary, find_mac_app, is_valid_uuid,
    now_iso, parse_timestamp_ms, paths_match_project, resolve_app_data_dirs, resolve_path_lexical,
    resolve_xdg_data_home, safe_stat_mtime_iso, safe_stat_mtime_ms, sanitize_safe_id,
    shell_quote_double, synthesize_markdown_context, walk_files,
};
use crate::tier1::pi::{
    encode_pi_project_path, extract_id_from_pi_filename, format_pi_timestamp_for_filename,
    parse_pi_session_file, write_pi_native_jsonl, ParsedPiSession,
};
use crate::types::{
    AdapterEnv, ExportOptions, ExportedSession, HarnessAdapter, HarnessDetection,
    HydratedHeadSnapshot, ListFilter, LiveSessionSummary, RestoreMode, RestoreOptions,
    RestoreResult,
};
use huma_core::ids::HarnessId;
use huma_core::model::TurnRole;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PiFamilyKind {
    Omp,
    Stepcode,
    Raft,
    Cindy,
}

#[derive(Debug, Clone)]
pub struct PiFamilyAdapter {
    pub kind: PiFamilyKind,
    pub root_dir_override: Option<PathBuf>,
    pub default_env: Option<AdapterEnv>,
}

impl PiFamilyAdapter {
    pub fn omp() -> Self {
        Self {
            kind: PiFamilyKind::Omp,
            root_dir_override: None,
            default_env: None,
        }
    }

    pub fn stepcode() -> Self {
        Self {
            kind: PiFamilyKind::Stepcode,
            root_dir_override: None,
            default_env: None,
        }
    }

    pub fn raft() -> Self {
        Self {
            kind: PiFamilyKind::Raft,
            root_dir_override: None,
            default_env: None,
        }
    }

    pub fn cindy() -> Self {
        Self {
            kind: PiFamilyKind::Cindy,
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
            PiFamilyKind::Omp => Some("omp"),
            PiFamilyKind::Stepcode | PiFamilyKind::Raft | PiFamilyKind::Cindy => None,
        }
    }

    fn resolve_omp_dirs(&self, env: &AdapterEnv) -> (PathBuf, PathBuf, PathBuf, PathBuf, PathBuf) {
        let omp_dir = if let Some(ref custom) = self.root_dir_override {
            custom.clone()
        } else if let Some(env_dir) = env.env_var("OMP_HOME") {
            resolve_path_lexical(env, env_dir)
        } else {
            env.home_dir.join(".omp")
        };
        let agent_dir = omp_dir.join("agent");
        let main_sessions_dir = agent_dir.join("sessions");
        let profiles_dir = omp_dir.join("profiles");
        let xdg_sessions_dir = resolve_xdg_data_home(env).join("omp").join("sessions");
        (
            omp_dir,
            agent_dir,
            main_sessions_dir,
            profiles_dir,
            xdg_sessions_dir,
        )
    }

    fn resolve_stepcode_dirs(&self, env: &AdapterEnv) -> (Option<PathBuf>, PathBuf) {
        let env_dir = if let Some(ref custom) = self.root_dir_override {
            Some(custom.clone())
        } else {
            env.env_var("STEP_CODING_AGENT_DIR")
                .map(|s| resolve_path_lexical(env, s))
        };
        let default_agent_dir = env.home_dir.join(".stepcode").join("agent");
        (env_dir, default_agent_dir)
    }

    fn resolve_raft_agents_dir(&self, env: &AdapterEnv) -> PathBuf {
        let slock_home = if let Some(ref custom) = self.root_dir_override {
            custom.clone()
        } else if let Some(env_dir) = env.env_var("SLOCK_HOME") {
            resolve_path_lexical(env, env_dir)
        } else {
            env.home_dir.join(".slock")
        };
        slock_home.join("agents")
    }

    fn resolve_cindy_app_dirs(&self, env: &AdapterEnv) -> Vec<PathBuf> {
        if let Some(ref custom) = self.root_dir_override {
            return vec![custom.clone()];
        }
        if let Some(env_dir) = env.env_var("CINDY_DATA_DIR") {
            return vec![resolve_path_lexical(env, env_dir)];
        }
        resolve_app_data_dirs(env, &["Cindy", "CindyGlobal"])
    }

    fn native_restore_sessions_dir(&self, env: &AdapterEnv) -> Option<PathBuf> {
        match self.kind {
            PiFamilyKind::Omp => {
                let (_, _, main_sessions_dir, _, _) = self.resolve_omp_dirs(env);
                Some(main_sessions_dir)
            }
            PiFamilyKind::Stepcode => {
                let (env_dir, default_agent_dir) = self.resolve_stepcode_dirs(env);
                Some(match env_dir {
                    Some(d) => d.join("sessions"),
                    None => default_agent_dir.join("sessions"),
                })
            }
            PiFamilyKind::Raft | PiFamilyKind::Cindy => None,
        }
    }

    /// Discovers Pi v3 `.jsonl` files across all configured roots, recording any TCC-protected root.
    fn discover_session_files(&self, env: &AdapterEnv) -> (Vec<PathBuf>, Option<PathBuf>) {
        let mut files = Vec::new();
        let mut tcc_blocked: Option<PathBuf> = None;

        match self.kind {
            PiFamilyKind::Omp => {
                let (omp_dir, _, main_sessions_dir, profiles_dir, xdg_sessions_dir) =
                    self.resolve_omp_dirs(env);
                let mut roots = vec![main_sessions_dir, xdg_sessions_dir];
                if env.is_tcc_protected(&omp_dir) {
                    tcc_blocked.get_or_insert(omp_dir);
                } else if !env.is_tcc_protected(&profiles_dir) && profiles_dir.is_dir() {
                    if let Ok(entries) = fs::read_dir(&profiles_dir) {
                        for entry in entries.flatten() {
                            if entry.file_type().is_ok_and(|ft| ft.is_dir()) {
                                roots.push(entry.path().join("agent").join("sessions"));
                            }
                        }
                    }
                }
                for root in roots {
                    if env.is_tcc_protected(&root) {
                        tcc_blocked.get_or_insert(root);
                        continue;
                    }
                    if root.is_dir() {
                        files.extend(walk_files(&root, 5, |_, name| name.ends_with(".jsonl")));
                    }
                }
            }
            PiFamilyKind::Stepcode => {
                let (env_dir, default_agent_dir) = self.resolve_stepcode_dirs(env);
                let mut roots: Vec<PathBuf> = Vec::new();
                if let Some(ref ed) = env_dir {
                    roots.push(ed.join("sessions"));
                    roots.push(ed.join("agent").join("sessions"));
                }
                let def_sess = default_agent_dir.join("sessions");
                if !roots.contains(&def_sess) {
                    roots.push(def_sess);
                }
                for root in roots {
                    if env.is_tcc_protected(&root) {
                        tcc_blocked.get_or_insert(root);
                        continue;
                    }
                    if root.is_dir() {
                        files.extend(walk_files(&root, 5, |_, name| name.ends_with(".jsonl")));
                    }
                }
            }
            PiFamilyKind::Raft => {
                let agents_dir = self.resolve_raft_agents_dir(env);
                if env.is_tcc_protected(&agents_dir) {
                    tcc_blocked = Some(agents_dir);
                } else if agents_dir.is_dir() {
                    if let Ok(entries) = fs::read_dir(&agents_dir) {
                        for entry in entries.flatten() {
                            if !entry.file_type().is_ok_and(|ft| ft.is_dir()) {
                                continue;
                            }
                            for sub in [".pi-sessions", ".builtin-sessions"] {
                                let sess_dir = entry.path().join(sub);
                                if !env.is_tcc_protected(&sess_dir) && sess_dir.is_dir() {
                                    files.extend(walk_files(&sess_dir, 4, |_, name| {
                                        name.ends_with(".jsonl")
                                    }));
                                }
                            }
                        }
                    }
                }
            }
            PiFamilyKind::Cindy => {
                for app_dir in self.resolve_cindy_app_dirs(env) {
                    let sess_dir = app_dir.join("pi-agent-home").join("sessions");
                    if env.is_tcc_protected(&app_dir) || env.is_tcc_protected(&sess_dir) {
                        tcc_blocked.get_or_insert(sess_dir);
                        continue;
                    }
                    if sess_dir.is_dir() {
                        files.extend(walk_files(&sess_dir, 4, |_, name| name.ends_with(".jsonl")));
                    }
                }
            }
        }

        files.sort();
        files.dedup();
        (files, tcc_blocked)
    }

    fn parse_retagged(
        &self,
        file_path: &Path,
        opts: &ExportOptions,
    ) -> AdapterResult<ParsedPiSession> {
        let mut parsed = parse_pi_session_file(file_path, opts)?;
        if parsed.title.starts_with("Pi Session ") {
            let extra_title = extract_extra_pi_title(file_path);
            let first_user = parsed
                .turns
                .iter()
                .find(|t| t.role == TurnRole::User)
                .map(|t| t.content.as_str());
            parsed.title = derive_session_title(
                &[extra_title.as_deref(), first_user],
                self.display_name(),
                &parsed.session_id,
            );
        }
        Ok(parsed)
    }
}

fn extract_extra_pi_title(file_path: &Path) -> Option<String> {
    let raw = fs::read_to_string(file_path).ok()?;
    for line in raw.lines().take(20) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let is_title_rec = matches!(
            obj.get("type").and_then(Value::as_str),
            Some("title" | "session_info" | "session")
        );
        if is_title_rec {
            if let Some(t) = obj
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return Some(t.to_string());
            }
        }
    }
    None
}

#[async_trait::async_trait]
impl HarnessAdapter for PiFamilyAdapter {
    fn id(&self) -> HarnessId {
        match self.kind {
            PiFamilyKind::Omp => HarnessId::Omp,
            PiFamilyKind::Stepcode => HarnessId::Stepcode,
            PiFamilyKind::Raft => HarnessId::Raft,
            PiFamilyKind::Cindy => HarnessId::Cindy,
        }
    }

    fn display_name(&self) -> &'static str {
        match self.kind {
            PiFamilyKind::Omp => "oh-my-pi",
            PiFamilyKind::Stepcode => "StepCode",
            PiFamilyKind::Raft => "Raft",
            PiFamilyKind::Cindy => "Cindy",
        }
    }

    async fn detect(&self, env: &AdapterEnv) -> AdapterResult<HarnessDetection> {
        match self.kind {
            PiFamilyKind::Omp => {
                let (omp_dir, agent_dir, main_sessions_dir, profiles_dir, xdg_sessions_dir) =
                    self.resolve_omp_dirs(env);
                for cand in [main_sessions_dir, agent_dir, xdg_sessions_dir, profiles_dir] {
                    if !env.is_tcc_protected(&cand) && cand.exists() {
                        return Ok(HarnessDetection {
                            harness: self.id(),
                            display_name: self.display_name().to_string(),
                            detected: true,
                            data_dir: Some(cand),
                            details: None,
                        });
                    }
                }
                if let Some(bin) = find_binary("omp", env) {
                    let data = if !env.is_tcc_protected(&omp_dir) && omp_dir.exists() {
                        omp_dir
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
            }
            PiFamilyKind::Stepcode => {
                // Strictly directory-only detection to avoid colliding with Smallstep's `step` binary!
                let (env_dir, default_agent_dir) = self.resolve_stepcode_dirs(env);
                let mut candidates = Vec::new();
                if let Some(ed) = env_dir {
                    candidates.push(ed.join("sessions"));
                    candidates.push(ed);
                }
                candidates.push(default_agent_dir.join("sessions"));
                candidates.push(default_agent_dir);
                for cand in candidates {
                    if !env.is_tcc_protected(&cand) && cand.exists() {
                        return Ok(HarnessDetection {
                            harness: self.id(),
                            display_name: self.display_name().to_string(),
                            detected: true,
                            data_dir: Some(cand),
                            details: None,
                        });
                    }
                }
            }
            PiFamilyKind::Raft => {
                let agents_dir = self.resolve_raft_agents_dir(env);
                if !env.is_tcc_protected(&agents_dir) && agents_dir.exists() {
                    return Ok(HarnessDetection {
                        harness: self.id(),
                        display_name: self.display_name().to_string(),
                        detected: true,
                        data_dir: Some(agents_dir),
                        details: None,
                    });
                }
            }
            PiFamilyKind::Cindy => {
                let app_dirs = self.resolve_cindy_app_dirs(env);
                for app_dir in &app_dirs {
                    let pi_home = app_dir.join("pi-agent-home");
                    let sess = pi_home.join("sessions");
                    if !env.is_tcc_protected(&sess) && sess.exists() {
                        return Ok(HarnessDetection {
                            harness: self.id(),
                            display_name: self.display_name().to_string(),
                            detected: true,
                            data_dir: Some(sess),
                            details: None,
                        });
                    }
                    if !env.is_tcc_protected(&pi_home) && pi_home.exists() {
                        return Ok(HarnessDetection {
                            harness: self.id(),
                            display_name: self.display_name().to_string(),
                            detected: true,
                            data_dir: Some(pi_home),
                            details: None,
                        });
                    }
                }
                if let Some(mac_app) = find_mac_app(&["Cindy.app", "CindyGlobal.app"], env) {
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
                parent_conversation_id: parsed.parent_session,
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

        let mut matched: Option<ParsedPiSession> = None;
        for file_path in files {
            let Ok(parsed) = self.parse_retagged(&file_path, opts) else {
                continue;
            };
            let stem = file_path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            if parsed.session_id == conversation_id
                || extract_id_from_pi_filename(&file_path) == conversation_id
                || stem == conversation_id
            {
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

        let Some(sessions_dir) = self.native_restore_sessions_dir(&env) else {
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

        if env.is_tcc_protected(&sessions_dir) {
            return Err(AdapterError::TccProtectedPath {
                path: sessions_dir.display().to_string(),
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

        let encoded_dir = sessions_dir.join(encode_pi_project_path(&env, &target_cwd));
        let existing_in_target_dir = if encoded_dir.is_dir() {
            fs::read_dir(&encoded_dir)
                .ok()
                .into_iter()
                .flatten()
                .flatten()
                .find_map(|entry| {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if name.ends_with(&format!("_{session_id}.jsonl"))
                        || name == format!("{session_id}.jsonl")
                    {
                        Some(entry.path())
                    } else {
                        None
                    }
                })
        } else {
            None
        };

        if let Some(ref existing) = existing_in_target_dir {
            if !opts.force {
                return Err(AdapterError::RestoreFailed {
                    harness: self.id(),
                    message: format!(
                        "{} session file already exists at \"{}\". Pass force to overwrite it safely.",
                        self.display_name(),
                        existing.display()
                    ),
                });
            }
        }

        let created_at = if snapshot.session.created_at.trim().is_empty() {
            now_iso()
        } else {
            snapshot.session.created_at.clone()
        };
        let target_file = existing_in_target_dir.unwrap_or_else(|| {
            encoded_dir.join(format!(
                "{}_{session_id}.jsonl",
                format_pi_timestamp_for_filename(&created_at)
            ))
        });

        write_pi_native_jsonl(&target_file, &session_id, &target_cwd_str, snapshot)?;

        let launch_command = if let Some(cli) = self.cli_command() {
            format!(
                "cd {} && {cli} --session {}",
                shell_quote_double(&target_cwd_str),
                shell_quote_double(&target_file.to_string_lossy())
            )
        } else {
            format!(
                "Open {} with session file {}.",
                self.display_name(),
                target_file.display()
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
