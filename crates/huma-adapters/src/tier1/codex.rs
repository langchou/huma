//! Tier 1 Adapter #4: `codex` (OpenAI Codex CLI).
//!
//! Features:
//! - Honors `CODEX_HOME` env override; defaults to `~/.codex` (`sessions/YYYY/MM/DD/rollout-*.jsonl`)
//! - Parses `session_meta` (and legacy top-level `{ id, cwd }`), `response_item` (`reasoning`,
//!   `function_call`, `message`), and `event_msg` (`user_message`, `agent_message`/`agent_response`)
//!   with deduplication preferring `response_item` over `event_msg`
//! - Native rollout JSONL restore with remapped `cwd`, collision guard, and multi-head
//!   `target_conversation_id` coexistence

use crate::error::{AdapterError, AdapterResult};
use crate::generic::handoff::{create_handoff_restore, materialize_handoff_bundle};
use crate::generic::jsonl_driver::should_skip_by_mtime;
use crate::generic::utils::{
    atomic_write_file, derive_session_title, filter_turns_since_step, is_valid_uuid,
    normalize_timestamp_str, now_iso, parse_timestamp_ms, paths_match_project,
    resolve_path_lexical, safe_stat_mtime_iso, safe_stat_mtime_ms, sanitize_safe_id,
    shell_quote_double, synthesize_markdown_context, walk_files,
};
use crate::types::{
    AdapterEnv, ExportOptions, ExportedSession, ExportedTurn, HarnessAdapter, HarnessDetection,
    HydratedHeadSnapshot, ListFilter, LiveSessionSummary, RestoreMode, RestoreOptions,
    RestoreResult,
};
use chrono::{DateTime, Datelike, Timelike, Utc};
use huma_core::ids::HarnessId;
use huma_core::model::{ToolCall, TurnRole, TurnStatus, TurnType};
use regex::Regex;
use serde::Deserialize;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use uuid::Uuid;

#[derive(Debug, Clone, Default)]
pub struct CodexAdapter {
    pub codex_dir_override: Option<PathBuf>,
}

impl CodexAdapter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_dir(codex_dir: PathBuf) -> Self {
        Self {
            codex_dir_override: Some(codex_dir),
        }
    }

    pub fn resolve_dirs(&self, env: &AdapterEnv) -> (PathBuf, PathBuf) {
        let codex_dir = if let Some(ref custom) = self.codex_dir_override {
            custom.clone()
        } else if let Some(codex_home) = env.env_var("CODEX_HOME") {
            resolve_path_lexical(env, codex_home)
        } else {
            env.home_dir.join(".codex")
        };
        let sessions_dir = codex_dir.join("sessions");
        (codex_dir, sessions_dir)
    }

    fn find_all_rollout_files(&self, env: &AdapterEnv) -> Vec<PathBuf> {
        let (codex_dir, sessions_dir) = self.resolve_dirs(env);
        if env.is_tcc_protected(&codex_dir)
            || env.is_tcc_protected(&sessions_dir)
            || !sessions_dir.is_dir()
        {
            return Vec::new();
        }
        walk_files(&sessions_dir, 8, |_, name| name.ends_with(".jsonl"))
    }
}

fn trailing_uuid_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})$")
            .expect("valid UUID regex")
    })
}

fn extract_id_from_rollout_filename(file_path: &Path) -> String {
    let base = file_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    if let Some(caps) = trailing_uuid_regex().captures(&base) {
        if let Some(m) = caps.get(1) {
            return m.as_str().to_string();
        }
    }
    base.strip_prefix("rollout-").unwrap_or(&base).to_string()
}

fn extract_codex_content_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter_map(|b| b.get("text").and_then(Value::as_str))
            .filter(|s| !s.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n\n")
            .trim()
            .to_string(),
        _ => String::new(),
    }
}

#[derive(Debug, Deserialize)]
struct CodexSummaryPart {
    text: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CodexPayload {
    id: Option<String>,
    cwd: Option<String>,
    timestamp: Option<String>,
    #[serde(rename = "type")]
    payload_type: Option<String>,
    role: Option<String>,
    message: Option<String>,
    model: Option<String>,
    name: Option<String>,
    call_id: Option<String>,
    arguments: Option<Value>,
    summary: Option<Vec<CodexSummaryPart>>,
    content: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct CodexRolloutEnvelope {
    timestamp: Option<String>,
    #[serde(rename = "type")]
    entry_type: Option<String>,
    id: Option<String>,
    cwd: Option<String>,
    payload: Option<CodexPayload>,
}

#[derive(Debug, Clone)]
pub struct ParsedCodexSession {
    pub session_id: String,
    pub file_path: PathBuf,
    pub cwd: Option<String>,
    pub title: String,
    pub turns: Vec<ExportedTurn>,
    pub first_timestamp: Option<String>,
    pub last_timestamp: Option<String>,
}

pub fn parse_codex_rollout_file(file_path: &Path) -> AdapterResult<ParsedCodexSession> {
    let raw_text = fs::read_to_string(file_path)?;

    let mut session_id = extract_id_from_rollout_filename(file_path);
    let mut cwd: Option<String> = None;
    let mut first_timestamp: Option<String> = None;
    let mut last_timestamp: Option<String> = None;
    let mut pending_thinking: Option<String> = None;

    let mut response_turns: Vec<ExportedTurn> = Vec::new();
    let mut event_turns: Vec<ExportedTurn> = Vec::new();

    for line in raw_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<CodexRolloutEnvelope>(trimmed) else {
            continue;
        };

        let ts = entry
            .timestamp
            .as_deref()
            .and_then(normalize_timestamp_str)
            .or_else(|| {
                entry
                    .payload
                    .as_ref()
                    .and_then(|p| p.timestamp.as_deref())
                    .and_then(normalize_timestamp_str)
            });
        if let Some(ref t) = ts {
            if first_timestamp.is_none() {
                first_timestamp = Some(t.clone());
            }
            last_timestamp = Some(t.clone());
        }

        if entry.entry_type.as_deref() == Some("session_meta") {
            if let Some(ref p) = entry.payload {
                if let Some(id) = p.id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    session_id = id.to_string();
                }
                if let Some(c) = p.cwd.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    cwd = Some(c.to_string());
                }
            }
            continue;
        }

        // Legacy top-level meta line without envelope `type`
        if entry.entry_type.is_none() {
            if let Some(id) = entry.id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                session_id = id.to_string();
                if let Some(c) = entry.cwd.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    cwd = Some(c.to_string());
                }
                continue;
            }
        }

        if entry.entry_type.as_deref() == Some("response_item") {
            if let Some(p) = entry.payload {
                match p.payload_type.as_deref() {
                    Some("reasoning") => {
                        if let Some(summary) = p.summary {
                            let text = summary
                                .into_iter()
                                .filter_map(|s| s.text)
                                .filter(|s| !s.trim().is_empty())
                                .collect::<Vec<_>>()
                                .join("\n")
                                .trim()
                                .to_string();
                            if !text.is_empty() {
                                pending_thinking = Some(text);
                            }
                        }
                        continue;
                    }
                    Some("function_call") => {
                        if let Some(name) =
                            p.name.as_deref().map(str::trim).filter(|s| !s.is_empty())
                        {
                            let parsed_args = p.arguments.map(|arg_val| {
                                if let Some(s) = arg_val.as_str() {
                                    serde_json::from_str::<Value>(s).unwrap_or(arg_val)
                                } else {
                                    arg_val
                                }
                            });
                            let tc = ToolCall {
                                id: p.call_id,
                                name: name.to_string(),
                                arguments: parsed_args,
                                output: None,
                                error: None,
                            };
                            let seq = (response_turns.len() as u64) + 1;
                            response_turns.push(ExportedTurn {
                                step_index: Some(seq),
                                role: TurnRole::Assistant,
                                turn_type: TurnType::ToolCall,
                                content: format!("[Tool call: {name}]"),
                                thinking: pending_thinking.take(),
                                tool_calls: vec![tc],
                                model: p.model,
                                status: TurnStatus::Completed,
                                usage: None,
                                code_provenance: None,
                                created_at: ts.unwrap_or_else(now_iso),
                                native_turn_id: None,
                                native_parent_turn_id: None,
                                metadata: None,
                            });
                        }
                        continue;
                    }
                    Some("message") => {
                        let role = match p.role.as_deref() {
                            Some("user") => TurnRole::User,
                            Some("assistant") => TurnRole::Assistant,
                            _ => continue,
                        };
                        let text = extract_codex_content_text(p.content.as_ref());
                        if text.is_empty() {
                            continue;
                        }
                        let thinking = if role == TurnRole::Assistant {
                            pending_thinking.take()
                        } else {
                            None
                        };
                        let seq = (response_turns.len() as u64) + 1;
                        response_turns.push(ExportedTurn {
                            step_index: Some(seq),
                            role,
                            turn_type: TurnType::Message,
                            content: text,
                            thinking,
                            tool_calls: Vec::new(),
                            model: p.model,
                            status: TurnStatus::Completed,
                            usage: None,
                            code_provenance: None,
                            created_at: ts.unwrap_or_else(now_iso),
                            native_turn_id: None,
                            native_parent_turn_id: None,
                            metadata: None,
                        });
                        continue;
                    }
                    _ => {}
                }
            }
            continue;
        }

        if entry.entry_type.as_deref() == Some("event_msg") {
            if let Some(p) = entry.payload {
                let Some(msg) = p
                    .message
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                match p.payload_type.as_deref() {
                    Some("user_message") => {
                        let seq = (event_turns.len() as u64) + 1;
                        event_turns.push(ExportedTurn {
                            step_index: Some(seq),
                            role: TurnRole::User,
                            turn_type: TurnType::Message,
                            content: msg.to_string(),
                            thinking: None,
                            tool_calls: Vec::new(),
                            model: None,
                            status: TurnStatus::Completed,
                            usage: None,
                            code_provenance: None,
                            created_at: ts.unwrap_or_else(now_iso),
                            native_turn_id: None,
                            native_parent_turn_id: None,
                            metadata: None,
                        });
                    }
                    Some("agent_message" | "agent_response") => {
                        let seq = (event_turns.len() as u64) + 1;
                        event_turns.push(ExportedTurn {
                            step_index: Some(seq),
                            role: TurnRole::Assistant,
                            turn_type: TurnType::Message,
                            content: msg.to_string(),
                            thinking: None,
                            tool_calls: Vec::new(),
                            model: None,
                            status: TurnStatus::Completed,
                            usage: None,
                            code_provenance: None,
                            created_at: ts.unwrap_or_else(now_iso),
                            native_turn_id: None,
                            native_parent_turn_id: None,
                            metadata: None,
                        });
                    }
                    _ => {}
                }
            }
        }
    }

    // Prefer structured `response_item` turns; fall back to `event_msg` only when empty
    let turns = if !response_turns.is_empty() {
        response_turns
    } else {
        event_turns
    };
    let first_user = turns
        .iter()
        .find(|t| t.role == TurnRole::User)
        .map(|t| t.content.as_str());
    let title = derive_session_title(&[first_user], "Codex", &session_id);

    Ok(ParsedCodexSession {
        session_id,
        file_path: file_path.to_path_buf(),
        cwd,
        title,
        turns,
        first_timestamp,
        last_timestamp,
    })
}

fn write_codex_native_rollout(
    target_file: &Path,
    session_id: &str,
    target_cwd: &str,
    snapshot: &HydratedHeadSnapshot,
) -> AdapterResult<()> {
    let created_at = if snapshot.session.created_at.trim().is_empty() {
        now_iso()
    } else {
        snapshot.session.created_at.clone()
    };

    let mut lines = Vec::new();
    lines.push(serde_json::to_string(&serde_json::json!({
        "timestamp": created_at,
        "type": "session_meta",
        "payload": {
            "id": session_id,
            "timestamp": created_at,
            "cwd": target_cwd,
            "originator": "huma",
            "cli_version": "0.2.7",
            "source": "cli",
        }
    }))?);

    for turn in &snapshot.turns {
        if !matches!(turn.role, TurnRole::User | TurnRole::Assistant) {
            continue;
        }
        if turn.role == TurnRole::Assistant {
            if let Some(ref thinking) = turn.thinking {
                if !thinking.trim().is_empty() {
                    lines.push(serde_json::to_string(&serde_json::json!({
                        "timestamp": turn.created_at,
                        "type": "response_item",
                        "payload": {
                            "type": "reasoning",
                            "summary": [{ "type": "summary_text", "text": thinking }],
                        }
                    }))?);
                }
            }
        }

        let content_type = if turn.role == TurnRole::User {
            "input_text"
        } else {
            "output_text"
        };
        let mut msg_payload = serde_json::json!({
            "type": "message",
            "role": turn.role.as_str(),
            "content": [{ "type": content_type, "text": turn.content }],
        });
        if turn.role == TurnRole::Assistant {
            if let Some(ref model) = turn.model {
                if let Some(obj) = msg_payload.as_object_mut() {
                    obj.insert("model".into(), Value::String(model.clone()));
                }
            }
        }
        lines.push(serde_json::to_string(&serde_json::json!({
            "timestamp": turn.created_at,
            "type": "response_item",
            "payload": msg_payload,
        }))?);

        lines.push(serde_json::to_string(&serde_json::json!({
            "timestamp": turn.created_at,
            "type": "event_msg",
            "payload": {
                "type": if turn.role == TurnRole::User { "user_message" } else { "agent_message" },
                "message": turn.content,
            }
        }))?);
    }

    let body = format!("{}\n", lines.join("\n"));
    atomic_write_file(target_file, body.as_bytes())
}

#[async_trait::async_trait]
impl HarnessAdapter for CodexAdapter {
    fn id(&self) -> HarnessId {
        HarnessId::Codex
    }

    fn display_name(&self) -> &'static str {
        "Codex CLI"
    }

    async fn detect(&self, env: &AdapterEnv) -> AdapterResult<HarnessDetection> {
        let (codex_dir, sessions_dir) = self.resolve_dirs(env);
        for cand in [&sessions_dir, &codex_dir] {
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
        let mut summaries = Vec::new();

        for file_path in self.find_all_rollout_files(&env) {
            if should_skip_by_mtime(&file_path, filter.modified_after_ms) {
                continue;
            }
            let Ok(parsed) = parse_codex_rollout_file(&file_path) else {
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
        let (codex_dir, sessions_dir) = self.resolve_dirs(&env);
        if env.is_tcc_protected(&codex_dir) {
            return Err(AdapterError::TccProtectedPath {
                path: codex_dir.display().to_string(),
            });
        }
        if env.is_tcc_protected(&sessions_dir) {
            return Err(AdapterError::TccProtectedPath {
                path: sessions_dir.display().to_string(),
            });
        }
        let mut matched: Option<ParsedCodexSession> = None;

        for file_path in self.find_all_rollout_files(&env) {
            let Ok(parsed) = parse_codex_rollout_file(&file_path) else {
                continue;
            };
            if parsed.session_id == conversation_id {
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
            &[],
            &turns,
        );
        let created_at = m.first_timestamp.unwrap_or_else(now_iso);
        let updated_at = m
            .last_timestamp
            .unwrap_or_else(|| safe_stat_mtime_iso(&m.file_path));

        Ok(ExportedSession {
            harness: self.id(),
            conversation_id: m.session_id,
            title: m.title,
            workspace_paths: m.cwd.iter().cloned().collect(),
            project_path: m.cwd,
            code_commit_sha: None,
            code_branch: None,
            tags: vec!["codex".to_string()],
            created_at,
            updated_at,
            turns,
            artifacts: Vec::new(),
            context_markdown: Some(context_md),
            metadata: None,
        })
    }

    async fn restore_head(
        &self,
        snapshot: &HydratedHeadSnapshot,
        opts: &RestoreOptions,
    ) -> AdapterResult<RestoreResult> {
        let env = opts.effective_env();
        let (codex_dir, sessions_dir) = self.resolve_dirs(&env);

        if opts.mode == RestoreMode::Handoff || opts.dry_run {
            return create_handoff_restore(
                self.id(),
                self.display_name(),
                snapshot,
                opts,
                None::<fn(&Path, &Path) -> String>,
                Some("codex"),
            );
        }

        if env.is_tcc_protected(&codex_dir) {
            return Err(AdapterError::TccProtectedPath {
                path: codex_dir.display().to_string(),
            });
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
            if snapshot.head.harness == HarnessId::Codex {
                if let Some(cid) = candidate.filter(|c| is_valid_uuid(c)) {
                    cid.to_string()
                } else {
                    Uuid::new_v4().to_string()
                }
            } else {
                Uuid::new_v4().to_string()
            }
        };

        let existing_file = self.find_all_rollout_files(&env).into_iter().find(|f| {
            f.file_name()
                .map(|n| n.to_string_lossy().contains(&session_id))
                .unwrap_or(false)
        });
        if let Some(ref existing) = existing_file {
            if !opts.force {
                return Err(AdapterError::RestoreFailed {
                    harness: self.id(),
                    message: format!(
                        "Codex CLI rollout file already exists for session \"{session_id}\" at \"{}\". Pass force to overwrite it.",
                        existing.display()
                    ),
                });
            }
        }

        let stamp_dt: DateTime<Utc> = snapshot
            .snapshot
            .created_at
            .parse::<DateTime<Utc>>()
            .unwrap_or_else(|_| Utc::now());
        let year = format!("{:04}", stamp_dt.year());
        let month = format!("{:02}", stamp_dt.month());
        let day = format!("{:02}", stamp_dt.day());
        let fname_ts = format!(
            "{:04}-{:02}-{:02}T{:02}-{:02}-{:02}",
            stamp_dt.year(),
            stamp_dt.month(),
            stamp_dt.day(),
            stamp_dt.hour(),
            stamp_dt.minute(),
            stamp_dt.second()
        );

        let target_file = existing_file.unwrap_or_else(|| {
            sessions_dir
                .join(year)
                .join(month)
                .join(day)
                .join(format!("rollout-{fname_ts}-{session_id}.jsonl"))
        });

        write_codex_native_rollout(&target_file, &session_id, &target_cwd_str, snapshot)?;

        let launch_command = format!(
            "cd {} && codex resume {session_id}",
            shell_quote_double(&target_cwd_str)
        );
        let instructions = format!(
            "Wrote native Codex CLI rollout ({} turn(s)) to: {}\nResume natively with full scrollable history: {launch_command}",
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
