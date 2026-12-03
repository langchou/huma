//! Tier 1 Adapter #3: `claude-code` (Claude Code CLI).
//!
//! Features:
//! - Honors `CLAUDE_CONFIG_DIR` env override; defaults to `~/.claude` (`projects/<encoded>/*.jsonl`)
//! - Tracks `parentUuid` chain, filters sidechains (`agent-*.jsonl` & `isSidechain: true`)
//! - Parses `text`, `thinking`, `tool_use`, `tool_result` (paired by `tool_use_id`), `usage`, and `summary`
//! - Native JSONL restore with remapped project path, collision guard, and multi-head `target_conversation_id` coexistence

use crate::error::{AdapterError, AdapterResult};
use crate::generic::handoff::{create_handoff_restore, materialize_handoff_bundle};
use crate::generic::jsonl_driver::should_skip_by_mtime;
use crate::generic::utils::{
    atomic_write_file, derive_session_title, extract_text_from_json, filter_turns_since_step,
    is_valid_uuid, normalize_timestamp_str, now_iso, parse_timestamp_ms, paths_match_project,
    resolve_path_lexical, safe_stat_mtime_iso, safe_stat_mtime_ms, sanitize_safe_id,
    shell_quote_double, synthesize_markdown_context,
};
use crate::types::{
    AdapterEnv, ExportOptions, ExportedSession, ExportedTurn, HarnessAdapter, HarnessDetection,
    HydratedHeadSnapshot, ListFilter, LiveSessionSummary, RestoreMode, RestoreOptions,
    RestoreResult,
};
use huma_core::ids::HarnessId;
use huma_core::model::{TokenUsage, ToolCall, TurnRole, TurnStatus, TurnType};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Debug, Clone, Default)]
pub struct ClaudeCodeAdapter {
    pub claude_dir_override: Option<PathBuf>,
}

impl ClaudeCodeAdapter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_dir(claude_dir: PathBuf) -> Self {
        Self {
            claude_dir_override: Some(claude_dir),
        }
    }

    pub fn resolve_dirs(&self, env: &AdapterEnv) -> (PathBuf, PathBuf) {
        let claude_dir = if let Some(ref custom) = self.claude_dir_override {
            custom.clone()
        } else if let Some(cfg_dir) = env.env_var("CLAUDE_CONFIG_DIR") {
            resolve_path_lexical(env, cfg_dir)
        } else {
            env.home_dir.join(".claude")
        };
        let projects_dir = claude_dir.join("projects");
        (claude_dir, projects_dir)
    }

    fn find_all_session_files(&self, env: &AdapterEnv) -> Vec<PathBuf> {
        let (claude_dir, projects_dir) = self.resolve_dirs(env);
        if env.is_tcc_protected(&claude_dir)
            || env.is_tcc_protected(&projects_dir)
            || !projects_dir.is_dir()
        {
            return Vec::new();
        }
        let mut files = Vec::new();
        let Ok(proj_entries) = fs::read_dir(&projects_dir) else {
            return files;
        };
        for proj_entry in proj_entries.flatten() {
            let Ok(ft) = proj_entry.file_type() else {
                continue;
            };
            if !ft.is_dir() {
                continue;
            }
            let proj_dir = proj_entry.path();
            let Ok(file_entries) = fs::read_dir(&proj_dir) else {
                continue;
            };
            for file_entry in file_entries.flatten() {
                let Ok(fft) = file_entry.file_type() else {
                    continue;
                };
                if fft.is_file() {
                    let name = file_entry.file_name().to_string_lossy().into_owned();
                    if name.ends_with(".jsonl") {
                        files.push(file_entry.path());
                    }
                }
            }
        }
        files.sort();
        files
    }
}

/// Encodes an absolute project path into Claude Code's `~/.claude/projects/<encoded>/` folder name
/// (e.g. `/Users/a/proj` -> `-Users-a-proj`). TCC-safe via lexical path resolution.
pub fn encode_claude_project_path(env: &AdapterEnv, abs_path: &Path) -> String {
    let resolved = resolve_path_lexical(env, abs_path);
    resolved
        .to_string_lossy()
        .chars()
        .map(|ch| match ch {
            '/' | '\\' | ':' => '-',
            other => other,
        })
        .collect()
}

#[derive(Debug, Deserialize)]
struct RawClaudeUsage {
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    cache_read_input_tokens: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct RawClaudeMessage {
    role: Option<String>,
    model: Option<String>,
    content: Option<Value>,
    usage: Option<RawClaudeUsage>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawClaudeEntry {
    uuid: Option<String>,
    parent_uuid: Option<String>,
    session_id: Option<String>,
    is_sidechain: Option<bool>,
    cwd: Option<String>,
    timestamp: Option<String>,
    #[serde(rename = "type")]
    entry_type: Option<String>,
    summary: Option<String>,
    message: Option<RawClaudeMessage>,
}

#[derive(Debug, Clone)]
pub struct ParsedClaudeSession {
    pub session_id: String,
    pub file_path: PathBuf,
    pub cwd: Option<String>,
    pub title: String,
    pub turns: Vec<ExportedTurn>,
    pub models_used: Vec<String>,
    pub first_timestamp: Option<String>,
    pub last_timestamp: Option<String>,
    pub is_sidechain_file: bool,
}

pub fn parse_claude_session_file(
    file_path: &Path,
    opts: &ExportOptions,
) -> AdapterResult<ParsedClaudeSession> {
    let filename_base = file_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let is_sidechain_file = filename_base.starts_with("agent-");
    let raw_text = fs::read_to_string(file_path)?;

    let mut session_id = filename_base;
    let mut cwd: Option<String> = None;
    let mut explicit_summary: Option<String> = None;
    let mut first_user_text: Option<String> = None;
    let mut first_timestamp: Option<String> = None;
    let mut last_timestamp: Option<String> = None;
    let mut models_set: BTreeSet<String> = BTreeSet::new();
    let mut turns: Vec<ExportedTurn> = Vec::new();
    let mut tool_call_map: HashMap<String, (usize, usize)> = HashMap::new();
    let mut seq: u64 = 0;

    for line in raw_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<RawClaudeEntry>(trimmed) else {
            continue;
        };

        if let Some(sid) = entry
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            session_id = sid.to_string();
        }
        if cwd.is_none() {
            if let Some(c) = entry
                .cwd
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                cwd = Some(c.to_string());
            }
        }
        if entry.entry_type.as_deref() == Some("summary") {
            if let Some(s) = entry
                .summary
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                explicit_summary = Some(s.to_string());
            }
            continue;
        }

        if entry.is_sidechain.unwrap_or(false) && !opts.include_system_messages {
            continue;
        }

        let ts = entry
            .timestamp
            .as_deref()
            .and_then(normalize_timestamp_str);
        if let Some(ref t) = ts {
            if first_timestamp.is_none() {
                first_timestamp = Some(t.clone());
            }
            last_timestamp = Some(t.clone());
        }

        let msg_role = entry
            .message
            .as_ref()
            .and_then(|m| m.role.as_deref());
        let entry_type = entry.entry_type.as_deref().or(msg_role);
        let role = match entry_type {
            Some("user") => TurnRole::User,
            Some("assistant") => TurnRole::Assistant,
            _ => continue,
        };

        let Some(msg) = entry.message else {
            continue;
        };

        let mut text_parts: Vec<String> = Vec::new();
        let mut thinking_parts: Vec<String> = Vec::new();
        let mut tool_calls: Vec<ToolCall> = Vec::new();
        let mut saw_tool_result = false;

        match msg.content {
            Some(Value::String(s)) => {
                if !s.trim().is_empty() {
                    text_parts.push(s);
                }
            }
            Some(Value::Array(blocks)) => {
                for block in blocks {
                    let Some(obj) = block.as_object() else {
                        continue;
                    };
                    match obj.get("type").and_then(Value::as_str) {
                        Some("text") => {
                            if let Some(t) = obj.get("text").and_then(Value::as_str) {
                                if !t.trim().is_empty() {
                                    text_parts.push(t.to_string());
                                }
                            }
                        }
                        Some("thinking") => {
                            if let Some(th) = obj.get("thinking").and_then(Value::as_str) {
                                if !th.trim().is_empty() {
                                    thinking_parts.push(th.to_string());
                                }
                            }
                        }
                        Some("tool_use") => {
                            if let Some(name) = obj
                                .get("name")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                            {
                                tool_calls.push(ToolCall {
                                    id: obj
                                        .get("id")
                                        .and_then(Value::as_str)
                                        .map(ToString::to_string),
                                    name: name.to_string(),
                                    arguments: obj.get("input").cloned(),
                                    output: None,
                                    error: None,
                                });
                            }
                        }
                        Some("tool_result") => {
                            saw_tool_result = true;
                            let out_text = obj
                                .get("content")
                                .map(|v| extract_text_from_json(v).trim().to_string())
                                .unwrap_or_default();
                            let is_err = obj
                                .get("is_error")
                                .and_then(Value::as_bool)
                                .unwrap_or(false);

                            // Pair output/error back onto matching prior tool_use
                            if let Some(tool_use_id) =
                                obj.get("tool_use_id").and_then(Value::as_str)
                            {
                                if let Some(&(t_idx, tc_idx)) = tool_call_map.get(tool_use_id) {
                                    if let Some(prev_turn) = turns.get_mut(t_idx) {
                                        if let Some(tc) = prev_turn.tool_calls.get_mut(tc_idx) {
                                            if !out_text.is_empty() {
                                                tc.output = Some(Value::String(out_text.clone()));
                                                if is_err {
                                                    tc.error = Some(out_text.clone());
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            if opts.include_tool_results && !out_text.is_empty() {
                                text_parts.push(out_text);
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }

        let has_tool_results_only = saw_tool_result
            && text_parts.is_empty()
            && tool_calls.is_empty()
            && thinking_parts.is_empty();
        if has_tool_results_only && !opts.include_tool_results {
            continue;
        }

        let content = text_parts.join("\n\n").trim().to_string();
        let thinking = if thinking_parts.is_empty() {
            None
        } else {
            Some(thinking_parts.join("\n\n"))
        };
        if content.is_empty() && thinking.is_none() && tool_calls.is_empty() {
            continue;
        }

        if role == TurnRole::User && first_user_text.is_none() && !content.is_empty() {
            first_user_text = Some(content.clone());
        }

        let model = msg
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        if let Some(ref m) = model {
            models_set.insert(m.clone());
        }

        let usage = msg.usage.and_then(|u| {
            if u.input_tokens.is_none()
                && u.output_tokens.is_none()
                && u.cache_read_input_tokens.is_none()
            {
                return None;
            }
            let total = u.input_tokens.unwrap_or(0) + u.output_tokens.unwrap_or(0);
            Some(TokenUsage {
                input_tokens: u.input_tokens,
                output_tokens: u.output_tokens,
                cache_read_tokens: u.cache_read_input_tokens,
                total_tokens: Some(total),
            })
        });

        let is_tool_only = content.is_empty() && !tool_calls.is_empty();
        let final_content = if !content.is_empty() {
            content
        } else if !tool_calls.is_empty() {
            let names: Vec<&str> = tool_calls.iter().map(|t| t.name.as_str()).collect();
            format!("[Tool calls: {}]", names.join(", "))
        } else {
            "[Thinking]".to_string()
        };

        seq += 1;
        let turn_idx = turns.len();
        for (tc_idx, tc) in tool_calls.iter().enumerate() {
            if let Some(ref cid) = tc.id {
                tool_call_map.insert(cid.clone(), (turn_idx, tc_idx));
            }
        }

        turns.push(ExportedTurn {
            step_index: Some(seq),
            role,
            turn_type: if is_tool_only {
                TurnType::ToolCall
            } else {
                TurnType::Message
            },
            content: final_content,
            thinking,
            tool_calls,
            model,
            status: TurnStatus::Completed,
            usage,
            code_provenance: None,
            created_at: ts.unwrap_or_else(now_iso),
            native_turn_id: entry.uuid,
            native_parent_turn_id: entry.parent_uuid,
            metadata: None,
        });
    }

    let title = derive_session_title(
        &[explicit_summary.as_deref(), first_user_text.as_deref()],
        "Claude Code",
        &session_id,
    );

    Ok(ParsedClaudeSession {
        session_id,
        file_path: file_path.to_path_buf(),
        cwd,
        title,
        turns,
        models_used: models_set.into_iter().collect(),
        first_timestamp,
        last_timestamp,
        is_sidechain_file,
    })
}

/// Writes a native Claude Code `.jsonl` session file with a linear `parentUuid` chain.
/// Intentionally omits `tool_use` blocks on restored assistant turns to avoid unmatched
/// `tool_result` API errors when resuming natively with `claude --resume`.
pub fn write_claude_native_jsonl(
    target_file: &Path,
    session_id: &str,
    target_cwd: &str,
    snapshot: &HydratedHeadSnapshot,
) -> AdapterResult<()> {
    let mut lines = Vec::new();
    let mut prev_uuid: Option<String> = None;

    for turn in &snapshot.turns {
        if !matches!(turn.role, TurnRole::User | TurnRole::Assistant) {
            continue;
        }
        let entry_uuid = Uuid::new_v4().to_string();
        let is_assistant = turn.role == TurnRole::Assistant;

        let content_val = if is_assistant {
            let mut blocks = Vec::new();
            if let Some(ref thinking) = turn.thinking {
                if !thinking.trim().is_empty() {
                    blocks.push(serde_json::json!({
                        "type": "thinking",
                        "thinking": thinking,
                    }));
                }
            }
            if !turn.content.trim().is_empty() || blocks.is_empty() {
                blocks.push(serde_json::json!({
                    "type": "text",
                    "text": turn.content,
                }));
            }
            Value::Array(blocks)
        } else {
            Value::String(turn.content.clone())
        };

        let mut msg_obj = Map::new();
        msg_obj.insert("role".into(), Value::String(turn.role.as_str().into()));
        msg_obj.insert("content".into(), content_val);
        if is_assistant {
            if let Some(ref model) = turn.model {
                msg_obj.insert("model".into(), Value::String(model.clone()));
            }
            if let Some(ref usage) = turn.usage {
                let mut u_obj = Map::new();
                if let Some(i) = usage.input_tokens {
                    u_obj.insert("input_tokens".into(), Value::from(i));
                }
                if let Some(o) = usage.output_tokens {
                    u_obj.insert("output_tokens".into(), Value::from(o));
                }
                if let Some(c) = usage.cache_read_tokens {
                    u_obj.insert("cache_read_input_tokens".into(), Value::from(c));
                }
                if !u_obj.is_empty() {
                    msg_obj.insert("usage".into(), Value::Object(u_obj));
                }
            }
        }

        let record = serde_json::json!({
            "parentUuid": prev_uuid,
            "isSidechain": false,
            "userType": "external",
            "cwd": target_cwd,
            "sessionId": session_id,
            "version": "2.0.0",
            "type": turn.role.as_str(),
            "uuid": entry_uuid,
            "timestamp": turn.created_at,
            "message": Value::Object(msg_obj),
        });
        lines.push(serde_json::to_string(&record)?);
        prev_uuid = Some(entry_uuid);
    }

    let body = format!("{}\n", lines.join("\n"));
    atomic_write_file(target_file, body.as_bytes())
}

#[async_trait::async_trait]
impl HarnessAdapter for ClaudeCodeAdapter {
    fn id(&self) -> HarnessId {
        HarnessId::ClaudeCode
    }

    fn display_name(&self) -> &'static str {
        "Claude Code"
    }

    async fn detect(&self, env: &AdapterEnv) -> AdapterResult<HarnessDetection> {
        let (claude_dir, projects_dir) = self.resolve_dirs(env);
        for cand in [&projects_dir, &claude_dir] {
            if !env.is_tcc_protected(cand) && cand.exists() {
                return Ok(HarnessDetection {
                    harness: self.id(),
                    display_name: self.display_name().to_string(),
                    detected: true,
                    data_dir: Some(cand.clone()),
                    details: None,
                });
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
        let env = filter.effective_env();
        let default_opts = ExportOptions {
            env: Some(env.clone()),
            include_tool_results: false,
            include_system_messages: false,
            include_native_mirror: false,
            include_full_transcript: false,
            since_step_index: None,
        };

        let mut summaries = Vec::new();
        for file_path in self.find_all_session_files(&env) {
            if should_skip_by_mtime(&file_path, filter.modified_after_ms) {
                continue;
            }
            let Ok(parsed) = parse_claude_session_file(&file_path, &default_opts) else {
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

            let mtime_iso = safe_stat_mtime_iso(&file_path);
            let updated_at = parsed.last_timestamp.unwrap_or(mtime_iso);
            let updated_mtime_ms =
                parse_timestamp_ms(&updated_at).or_else(|| safe_stat_mtime_ms(&file_path));

            summaries.push(LiveSessionSummary {
                harness: self.id(),
                conversation_id: parsed.session_id,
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
        let env = opts.effective_env();
        let (claude_dir, projects_dir) = self.resolve_dirs(&env);
        if env.is_tcc_protected(&claude_dir) {
            return Err(AdapterError::TccProtectedPath {
                path: claude_dir.display().to_string(),
            });
        }
        if env.is_tcc_protected(&projects_dir) {
            return Err(AdapterError::TccProtectedPath {
                path: projects_dir.display().to_string(),
            });
        }
        let mut matched: Option<ParsedClaudeSession> = None;

        for file_path in self.find_all_session_files(&env) {
            let Ok(parsed) = parse_claude_session_file(&file_path, opts) else {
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
        let created_at = m.first_timestamp.unwrap_or_else(now_iso);
        let updated_at = m
            .last_timestamp
            .unwrap_or_else(|| safe_stat_mtime_iso(&m.file_path));
        let metadata = if m.models_used.is_empty() {
            None
        } else {
            Some(serde_json::json!({ "modelsUsed": m.models_used }))
        };

        Ok(ExportedSession {
            harness: self.id(),
            conversation_id: m.session_id,
            title: m.title,
            workspace_paths: m.cwd.iter().cloned().collect(),
            project_path: m.cwd,
            code_commit_sha: None,
            code_branch: None,
            tags: vec!["claude-code".to_string()],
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
        let env = opts.effective_env();
        let (claude_dir, projects_dir) = self.resolve_dirs(&env);

        if opts.mode == RestoreMode::Handoff || opts.dry_run {
            return create_handoff_restore(
                self.id(),
                self.display_name(),
                snapshot,
                opts,
                None::<fn(&Path, &Path) -> String>,
                Some("claude"),
            );
        }

        if env.is_tcc_protected(&claude_dir) {
            return Err(AdapterError::TccProtectedPath {
                path: claude_dir.display().to_string(),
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
            if snapshot.head.harness == HarnessId::ClaudeCode {
                if let Some(cid) = candidate.filter(|c| is_valid_uuid(c)) {
                    cid.to_string()
                } else {
                    Uuid::new_v4().to_string()
                }
            } else {
                Uuid::new_v4().to_string()
            }
        };

        let encoded_dir = projects_dir.join(encode_claude_project_path(&env, &target_cwd));
        let target_file = encoded_dir.join(format!("{session_id}.jsonl"));

        if target_file.is_file() && !opts.force {
            return Err(AdapterError::RestoreFailed {
                harness: self.id(),
                message: format!(
                    "Claude Code session file already exists at \"{}\". Pass force to overwrite it safely.",
                    target_file.display()
                ),
            });
        }

        write_claude_native_jsonl(&target_file, &session_id, &target_cwd_str, snapshot)?;

        let launch_command = format!(
            "cd {} && claude --resume {session_id}",
            shell_quote_double(&target_cwd_str)
        );
        let instructions = format!(
            "Wrote native Claude Code transcript ({} turn(s)) to: {}\nResume natively with full scrollable history: {launch_command}",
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
