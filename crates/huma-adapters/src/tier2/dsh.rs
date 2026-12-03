//! Tier 2 Adapter #9: `dsh` (DeepSeek Harness).
//!
//! Features:
//! - Honors `DSH_HOME` env override; defaults to `~/.dsh`
//! - Walks `sessions/**` for `session*.jsonl`, `session*.jsonl.zstd`, and `session*.jsonl.zst`
//!   with native pure-Rust `zstd` decompression and graceful resilience to corrupt archives
//! - Extracts `reasoning_content` (DeepSeek Reasoner thinking), header metadata, and titles
//! - Hermetic binary (`dsh`) + macOS app bundle detection (`DeepSeek Harness.app`, `DSH NEXT.app`, `DSH Desktop.app`)
//! - `RestoreMode::Handoff` and pure-lexical macOS TCC zero-syscall protection

use crate::error::{AdapterError, AdapterResult};
use crate::generic::handoff::create_handoff_restore;
use crate::generic::jsonl_driver::should_skip_by_mtime;
use crate::generic::message_parser::build_turns_from_generic_records;
use crate::generic::utils::{
    derive_session_title, filter_turns_since_step, find_binary, find_mac_app, normalize_timestamp,
    parse_timestamp_ms, paths_match_project, resolve_path_lexical, safe_stat_mtime_iso,
    safe_stat_mtime_ms, synthesize_markdown_context, walk_files,
};
use crate::types::{
    AdapterEnv, ExportOptions, ExportedSession, ExportedTurn, HarnessAdapter, HarnessDetection,
    HydratedHeadSnapshot, ListFilter, LiveSessionSummary, RestoreOptions, RestoreResult,
};
use huma_core::ids::HarnessId;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default)]
pub struct DshAdapter {
    pub dsh_home_override: Option<PathBuf>,
    pub default_env: Option<AdapterEnv>,
}

impl DshAdapter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_env(env: AdapterEnv) -> Self {
        Self {
            dsh_home_override: None,
            default_env: Some(env),
        }
    }

    pub fn with_dir(dsh_home: PathBuf) -> Self {
        Self {
            dsh_home_override: Some(dsh_home),
            default_env: None,
        }
    }

    fn effective_env(&self, override_env: Option<&AdapterEnv>) -> AdapterEnv {
        override_env
            .cloned()
            .or_else(|| self.default_env.clone())
            .unwrap_or_else(AdapterEnv::current)
    }

    /// Returns `(dsh_home, sessions_dir)`.
    pub fn resolve_dirs(&self, env: &AdapterEnv) -> (PathBuf, PathBuf) {
        let dsh_home = if let Some(ref custom) = self.dsh_home_override {
            custom.clone()
        } else if let Some(env_dir) = env.env_var("DSH_HOME") {
            resolve_path_lexical(env, env_dir)
        } else {
            env.home_dir.join(".dsh")
        };
        let sessions_dir = dsh_home.join("sessions");
        (dsh_home, sessions_dir)
    }

    fn find_files(&self, env: &AdapterEnv) -> (Vec<PathBuf>, Option<PathBuf>) {
        let (dsh_home, sessions_dir) = self.resolve_dirs(env);
        if env.is_tcc_protected(&dsh_home) {
            return (Vec::new(), Some(dsh_home));
        }
        if env.is_tcc_protected(&sessions_dir) {
            return (Vec::new(), Some(sessions_dir));
        }
        if !sessions_dir.is_dir() {
            return (Vec::new(), None);
        }
        let files = walk_files(&sessions_dir, 6, |_, name| is_dsh_session_filename(name));
        (files, None)
    }
}

fn is_dsh_session_filename(name: &str) -> bool {
    name.starts_with("session")
        && (name.ends_with(".jsonl")
            || name.ends_with(".jsonl.zstd")
            || name.ends_with(".jsonl.zst"))
}

const ZSTD_FRAME_MAGIC: [u8; 4] = [0x28, 0xB5, 0x2F, 0xFD];

fn read_dsh_text(file_path: &Path) -> Option<String> {
    let name = file_path.file_name()?.to_string_lossy();
    if name.ends_with(".zstd") || name.ends_with(".zst") {
        let raw = fs::read(file_path).ok()?;
        if raw.len() < 4 || raw[0..4] != ZSTD_FRAME_MAGIC {
            return None;
        }
        let decompressed = huma_core::cas::decode_hchk1(&raw).ok()?;
        Some(String::from_utf8_lossy(&decompressed).into_owned())
    } else {
        fs::read_to_string(file_path).ok()
    }
}

#[derive(Debug, Clone)]
struct ParsedDshSession {
    session_id: String,
    cwd: Option<String>,
    title: String,
    turns: Vec<ExportedTurn>,
    models_used: Vec<String>,
    first_timestamp: String,
    last_timestamp: String,
}

fn parse_dsh_session_file(file_path: &Path, opts: &ExportOptions) -> Option<ParsedDshSession> {
    let raw_text = read_dsh_text(file_path)?;

    let mut session_id = file_path
        .parent()
        .and_then(|p| p.file_name())
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "session".to_string());
    let mut cwd: Option<String> = None;
    let mut explicit_title: Option<String> = None;
    let mut meta_created: Option<String> = None;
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
        let t = entry
            .get("type")
            .and_then(Value::as_str)
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();

        if matches!(t.as_str(), "session" | "meta" | "session_start" | "header") {
            if let Some(id) = entry
                .get("id")
                .or_else(|| entry.get("session_id"))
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
                if let Some(ti) = entry
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    explicit_title = Some(ti.to_string());
                }
            }
            if meta_created.is_none() {
                meta_created = entry
                    .get("timestamp")
                    .or_else(|| entry.get("created_at"))
                    .or_else(|| entry.get("createdAt"))
                    .and_then(normalize_timestamp);
            }
            continue;
        }

        if matches!(t.as_str(), "title" | "summary") {
            if let Some(ti) = entry
                .get("title")
                .or_else(|| entry.get("summary"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                explicit_title = Some(ti.to_string());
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
        records.push(val);
    }

    let built = build_turns_from_generic_records(HarnessId::Dsh, &records, opts);
    let mtime_iso = safe_stat_mtime_iso(file_path);

    Some(ParsedDshSession {
        title: derive_session_title(
            &[explicit_title.as_deref(), built.first_user_text.as_deref()],
            "DeepSeek Harness",
            &session_id,
        ),
        session_id,
        cwd,
        turns: built.turns,
        models_used: built.models_used,
        first_timestamp: meta_created
            .or(built.first_timestamp)
            .unwrap_or_else(|| mtime_iso.clone()),
        last_timestamp: built.last_timestamp.unwrap_or(mtime_iso),
    })
}

#[async_trait::async_trait]
impl HarnessAdapter for DshAdapter {
    fn id(&self) -> HarnessId {
        HarnessId::Dsh
    }

    fn display_name(&self) -> &'static str {
        "DeepSeek Harness"
    }

    async fn detect(&self, env: &AdapterEnv) -> AdapterResult<HarnessDetection> {
        let (dsh_home, sessions_dir) = self.resolve_dirs(env);
        if !env.is_tcc_protected(&sessions_dir) && sessions_dir.exists() {
            return Ok(HarnessDetection {
                harness: self.id(),
                display_name: self.display_name().to_string(),
                detected: true,
                data_dir: Some(sessions_dir),
                details: None,
            });
        }
        if !env.is_tcc_protected(&dsh_home) && dsh_home.exists() {
            return Ok(HarnessDetection {
                harness: self.id(),
                display_name: self.display_name().to_string(),
                detected: true,
                data_dir: Some(dsh_home),
                details: None,
            });
        }
        if let Some(bin) = find_binary("dsh", env) {
            return Ok(HarnessDetection {
                harness: self.id(),
                display_name: self.display_name().to_string(),
                detected: true,
                data_dir: Some(bin),
                details: None,
            });
        }
        if let Some(mac_app) =
            find_mac_app(&["DeepSeek Harness.app", "DSH NEXT.app", "DSH Desktop.app"], env)
        {
            return Ok(HarnessDetection {
                harness: self.id(),
                display_name: self.display_name().to_string(),
                detected: true,
                data_dir: Some(mac_app),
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
        let mut by_id: HashMap<String, LiveSessionSummary> = HashMap::new();

        for file_path in files {
            if should_skip_by_mtime(&file_path, filter.modified_after_ms) {
                continue;
            }
            let Some(parsed) = parse_dsh_session_file(&file_path, &default_opts) else {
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
            let summary = LiveSessionSummary {
                harness: self.id(),
                conversation_id: parsed.session_id.clone(),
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
        let (files, tcc_blocked) = self.find_files(&env);
        if let Some(blocked) = tcc_blocked {
            return Err(AdapterError::TccProtectedPath {
                path: blocked.display().to_string(),
            });
        }

        let mut matched: Option<ParsedDshSession> = None;
        for file_path in files {
            if let Some(parsed) = parse_dsh_session_file(&file_path, opts) {
                if parsed.session_id == conversation_id {
                    matched = Some(parsed);
                    break;
                }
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
            tags: vec!["dsh".to_string()],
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
            Some("dsh"),
        )
    }
}
