//! Tier 2 Adapter #12: `minimax-code` (MiniMax Code).
//!
//! Features:
//! - Honors `MINIMAX_DATA_DIR` env override; defaults to `~/.minimax` (`v2/sessions/**/messages*.jsonl`)
//! - Groups multi-part `messages*.jsonl` files per session directory and enriches from `session.json` /
//!   `meta.json` / `metadata.json`
//! - Hermetic binary (`mcode`) + macOS app (`MiniMax Code.app`) detection, `RestoreMode::Handoff`,
//!   and macOS TCC zero-syscall protection

use crate::error::{AdapterError, AdapterResult};
use crate::generic::handoff::create_handoff_restore;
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
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default)]
pub struct MiniMaxCodeAdapter {
    pub root_dir_override: Option<PathBuf>,
    pub default_env: Option<AdapterEnv>,
}

impl MiniMaxCodeAdapter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_env(env: AdapterEnv) -> Self {
        Self {
            root_dir_override: None,
            default_env: Some(env),
        }
    }

    pub fn with_dir(root_dir: PathBuf) -> Self {
        Self {
            root_dir_override: Some(root_dir),
            default_env: None,
        }
    }

    fn effective_env(&self, override_env: Option<&AdapterEnv>) -> AdapterEnv {
        override_env
            .cloned()
            .or_else(|| self.default_env.clone())
            .unwrap_or_else(AdapterEnv::current)
    }

    /// Returns `(root_dir, sessions_dir)`.
    pub fn resolve_dirs(&self, env: &AdapterEnv) -> (PathBuf, PathBuf) {
        let root_dir = if let Some(ref custom) = self.root_dir_override {
            custom.clone()
        } else if let Some(env_dir) = env.env_var("MINIMAX_DATA_DIR") {
            resolve_path_lexical(env, env_dir)
        } else {
            env.home_dir.join(".minimax")
        };
        let sessions_dir = root_dir.join("v2").join("sessions");
        (root_dir, sessions_dir)
    }

    fn load_all_sessions(
        &self,
        env: &AdapterEnv,
        opts: &ExportOptions,
    ) -> (Vec<ParsedMiniMaxSession>, Option<PathBuf>) {
        let (root_dir, sessions_dir) = self.resolve_dirs(env);
        if env.is_tcc_protected(&root_dir) {
            return (Vec::new(), Some(root_dir));
        }
        if env.is_tcc_protected(&sessions_dir) {
            return (Vec::new(), Some(sessions_dir));
        }
        if !sessions_dir.is_dir() {
            return (Vec::new(), None);
        }

        let files = walk_files(&sessions_dir, 8, |_, name| {
            name.starts_with("messages") && name.ends_with(".jsonl")
        });

        let mut by_dir: BTreeMap<PathBuf, Vec<PathBuf>> = BTreeMap::new();
        for f in files {
            if let Some(parent) = f.parent() {
                by_dir.entry(parent.to_path_buf()).or_default().push(f);
            }
        }

        let mut results = Vec::new();
        for (dir, group) in by_dir {
            if let Some(parsed) = parse_minimax_session_dir(&dir, &group, opts) {
                if !parsed.turns.is_empty() {
                    results.push(parsed);
                }
            }
        }
        (results, None)
    }
}

#[derive(Debug, Clone)]
struct ParsedMiniMaxSession {
    session_id: String,
    cwd: Option<String>,
    title: String,
    turns: Vec<ExportedTurn>,
    models_used: Vec<String>,
    first_timestamp: String,
    last_timestamp: String,
    source_path: PathBuf,
}

fn parse_minimax_session_dir(
    session_dir: &Path,
    message_files: &[PathBuf],
    opts: &ExportOptions,
) -> Option<ParsedMiniMaxSession> {
    let mut session_id = session_dir
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "session".to_string());
    let mut cwd: Option<String> = None;
    let mut explicit_title: Option<String> = None;
    let mut meta_created: Option<String> = None;
    let mut meta_updated: Option<String> = None;

    for meta_name in ["session.json", "meta.json", "metadata.json"] {
        let meta_path = session_dir.join(meta_name);
        if !meta_path.is_file() {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&meta_path) else {
            continue;
        };
        let Ok(Value::Object(meta)) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        if let Some(s) = meta
            .get("sessionId")
            .or_else(|| meta.get("id"))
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
            .or_else(|| meta.get("workspacePath"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            cwd = Some(s.to_string());
        }
        meta_created = meta
            .get("createdAt")
            .or_else(|| meta.get("created_at"))
            .and_then(normalize_timestamp);
        meta_updated = meta
            .get("updatedAt")
            .or_else(|| meta.get("updated_at"))
            .and_then(normalize_timestamp);
        break;
    }

    let mut sorted_files = message_files.to_vec();
    sorted_files.sort();
    let mut records: Vec<Value> = Vec::new();
    let mut latest_mtime = String::new();
    let mut latest_file: Option<PathBuf> = None;

    for file_path in &sorted_files {
        let mtime = safe_stat_mtime_iso(file_path);
        if mtime > latest_mtime {
            latest_mtime = mtime;
            latest_file = Some(file_path.clone());
        }
        let Ok(raw) = fs::read_to_string(file_path) else {
            continue;
        };
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
                continue;
            };
            let Some(obj) = val.as_object() else {
                continue;
            };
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
            records.push(val);
        }
    }

    let built = build_turns_from_generic_records(HarnessId::MinimaxCode, &records, opts);
    let fallback_iso = if !latest_mtime.is_empty() {
        latest_mtime
    } else {
        safe_stat_mtime_iso(session_dir)
    };

    Some(ParsedMiniMaxSession {
        title: derive_session_title(
            &[explicit_title.as_deref(), built.first_user_text.as_deref()],
            "MiniMax Code",
            &session_id,
        ),
        session_id,
        cwd,
        turns: built.turns,
        models_used: built.models_used,
        first_timestamp: meta_created
            .or(built.first_timestamp)
            .unwrap_or_else(|| fallback_iso.clone()),
        last_timestamp: meta_updated.or(built.last_timestamp).unwrap_or(fallback_iso),
        source_path: latest_file.unwrap_or_else(|| session_dir.to_path_buf()),
    })
}

#[async_trait::async_trait]
impl HarnessAdapter for MiniMaxCodeAdapter {
    fn id(&self) -> HarnessId {
        HarnessId::MinimaxCode
    }

    fn display_name(&self) -> &'static str {
        "MiniMax Code"
    }

    async fn detect(&self, env: &AdapterEnv) -> AdapterResult<HarnessDetection> {
        let (root_dir, sessions_dir) = self.resolve_dirs(env);
        if !env.is_tcc_protected(&sessions_dir) && sessions_dir.exists() {
            return Ok(HarnessDetection {
                harness: self.id(),
                display_name: self.display_name().to_string(),
                detected: true,
                data_dir: Some(sessions_dir),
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
        if let Some(bin) = find_binary("mcode", env) {
            return Ok(HarnessDetection {
                harness: self.id(),
                display_name: self.display_name().to_string(),
                detected: true,
                data_dir: Some(bin),
                details: None,
            });
        }
        if let Some(mac_app) = find_mac_app(&["MiniMax Code.app"], env) {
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
            tags: vec!["minimax-code".to_string()],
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
            Some("mcode"),
        )
    }
}
