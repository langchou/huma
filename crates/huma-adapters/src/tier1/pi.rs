//! Tier 1 Adapter #8: `pi` (Pi Coding Agent).
//!
//! Features:
//! - Honors `PI_CODING_AGENT_DIR` / `PI_AGENT_DIR` env overrides; defaults to
//!   `~/.pi/agent/sessions/--<encoded-cwd>--/<timestamp>_<uuid>.jsonl`
//! - Full Pi v2/v3 tree-structured JSONL DAG parser (`id`, `parentId`, `session_info`,
//!   `model_change`, `compaction`, `branch_summary`, `custom_message`, `parentSession`,
//!   `thinking`, `toolCall`/`tool_use`, `toolResult` output/error pairing) + v1 linear fallback
//! - **Phase 1 Native Multi-Head Tree Restore (`PHASE1_SPEC.md` §7.2 #8)**:
//!   When `HydratedHeadSnapshot.extra_heads` contains sibling heads of the same Huma Session,
//!   writes ALL heads as a real multi-branch tree inside ONE Pi v3 `.jsonl` file (sharing common
//!   prefix `parentId`s with zero duplication and placing the primary head LAST so Pi resumes on
//!   it while every sibling head remains natively navigable in Pi's `/tree` view!)
//! - Also supports single-head restore, collision guard, `target_conversation_id` coexistence,
//!   and portable `RestoreMode::Handoff`

use crate::error::{AdapterError, AdapterResult};
use crate::generic::handoff::{create_handoff_restore, materialize_handoff_bundle};
use crate::generic::jsonl_driver::should_skip_by_mtime;
use crate::generic::utils::{
    atomic_write_file, derive_session_title, extract_text_from_json, filter_turns_since_step,
    is_generic_placeholder_title, is_redundant_prefix_title, is_valid_uuid, normalize_timestamp,
    normalize_timestamp_str, now_iso, parse_timestamp_ms, paths_match_project,
    resolve_path_lexical, safe_stat_mtime_iso, safe_stat_mtime_ms, sanitize_safe_id,
    shell_quote_double, synthesize_markdown_context, walk_files,
};
use crate::types::{
    AdapterEnv, ExportOptions, ExportedSession, ExportedTurn, HarnessAdapter, HarnessDetection,
    HydratedHeadSnapshot, ListFilter, LiveSessionSummary, RestoreMode, RestoreOptions,
    RestoreResult,
};
use huma_core::ids::{ContentHash, HarnessId};
use huma_core::model::{TokenUsage, ToolCall, TurnObject, TurnRole, TurnStatus, TurnType};
use regex::Regex;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use uuid::Uuid;

#[derive(Debug, Clone, Default)]
pub struct PiAdapter {
    pub agent_dir_override: Option<PathBuf>,
}

impl PiAdapter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_agent_dir(agent_dir: PathBuf) -> Self {
        Self {
            agent_dir_override: Some(agent_dir),
        }
    }

    /// Returns `(pi_dir, agent_dir, sessions_dir)`.
    pub fn resolve_dirs(&self, env: &AdapterEnv) -> (PathBuf, PathBuf, PathBuf) {
        if let Some(ref custom) = self.agent_dir_override {
            let pi_dir = custom
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| custom.clone());
            let sessions_dir = custom.join("sessions");
            return (pi_dir, custom.clone(), sessions_dir);
        }

        if let Some(override_dir) = env
            .env_var("PI_CODING_AGENT_DIR")
            .or_else(|| env.env_var("PI_AGENT_DIR"))
        {
            let agent_dir = resolve_path_lexical(env, override_dir);
            let pi_dir = agent_dir
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| agent_dir.clone());
            let sessions_dir = agent_dir.join("sessions");
            return (pi_dir, agent_dir, sessions_dir);
        }

        let pi_dir = env.home_dir.join(".pi");
        let agent_dir = pi_dir.join("agent");
        let sessions_dir = agent_dir.join("sessions");
        (pi_dir, agent_dir, sessions_dir)
    }

    fn find_all_session_files(&self, env: &AdapterEnv) -> Vec<PathBuf> {
        let (_, _, sessions_dir) = self.resolve_dirs(env);
        if env.is_tcc_protected(&sessions_dir) || !sessions_dir.is_dir() {
            return Vec::new();
        }
        walk_files(&sessions_dir, 6, |_, name| name.ends_with(".jsonl"))
    }
}

/// Encodes an absolute working directory into Pi Coding Agent's
/// `~/.pi/agent/sessions/--<encoded-cwd>--/` directory name.
/// Strips leading `/` or `\` and replaces `/`, `\`, `:` with `-`.
pub fn encode_pi_project_path(env: &AdapterEnv, abs_path: &Path) -> String {
    let resolved = resolve_path_lexical(env, abs_path);
    let raw = resolved.to_string_lossy();
    let stripped = raw.trim_start_matches(['/', '\\']);
    let cleaned: String = stripped
        .chars()
        .map(|ch| match ch {
            '/' | '\\' | ':' => '-',
            other => other,
        })
        .collect();
    format!("--{cleaned}--")
}

/// Formats an ISO-8601 timestamp into Pi's `<timestamp>_<uuid>.jsonl` filename prefix
/// (e.g. `2026-11-23T03-29-50-268Z`).
pub fn format_pi_timestamp_for_filename(iso: &str) -> String {
    let valid_iso = normalize_timestamp_str(iso).unwrap_or_else(now_iso);
    valid_iso.replace([':', '.'], "-")
}

fn trailing_uuid_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})$")
            .expect("valid trailing uuid regex")
    })
}

pub fn extract_id_from_pi_filename(file_path: &Path) -> String {
    let base = file_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    if let Some(caps) = trailing_uuid_regex().captures(&base) {
        if let Some(m) = caps.get(1) {
            return m.as_str().to_string();
        }
    }
    if let Some((_, after)) = base.split_once('_') {
        if !after.is_empty() {
            return after.to_string();
        }
    }
    base
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPiUsage {
    input: Option<u64>,
    output: Option<u64>,
    cache_read: Option<u64>,
    total_tokens: Option<u64>,
    #[serde(rename = "input_tokens")]
    input_tokens_snake: Option<u64>,
    #[serde(rename = "output_tokens")]
    output_tokens_snake: Option<u64>,
    #[serde(rename = "cache_read_input_tokens")]
    cache_read_input_tokens_snake: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPiMessage {
    role: Option<String>,
    content: Option<Value>,
    provider: Option<String>,
    model: Option<String>,
    stop_reason: Option<String>,
    usage: Option<RawPiUsage>,
    tool_call_id: Option<String>,
    is_error: Option<bool>,
    timestamp: Option<Value>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPiEntry {
    #[serde(rename = "type")]
    entry_type: Option<String>,
    id: Option<String>,
    parent_id: Option<String>,
    timestamp: Option<Value>,
    cwd: Option<String>,
    parent_session: Option<String>,
    name: Option<String>,
    provider: Option<String>,
    model_id: Option<String>,
    summary: Option<String>,
    content: Option<Value>,
    message: Option<RawPiMessage>,
}

#[derive(Debug, Clone)]
pub struct ParsedPiSession {
    pub session_id: String,
    pub file_path: PathBuf,
    pub cwd: Option<String>,
    pub parent_session: Option<String>,
    pub title: String,
    pub turns: Vec<ExportedTurn>,
    pub models_used: Vec<String>,
    pub first_timestamp: Option<String>,
    pub last_timestamp: Option<String>,
}

fn format_model_label(provider: Option<&str>, model: Option<&str>) -> Option<String> {
    let m = model?.trim();
    if m.is_empty() {
        return None;
    }
    if let Some(p) = provider.map(str::trim).filter(|s| !s.is_empty()) {
        if !m.contains('/') {
            return Some(format!("{p}/{m}"));
        }
    }
    Some(m.to_string())
}

fn split_model_label(model: Option<&str>) -> (Option<String>, Option<String>) {
    let Some(trimmed) = model.map(str::trim).filter(|s| !s.is_empty()) else {
        return (None, None);
    };
    if let Some((provider, model_id)) = trimmed.split_once('/') {
        if !provider.is_empty() && !model_id.is_empty() {
            return (Some(provider.to_string()), Some(model_id.to_string()));
        }
    }
    (None, Some(trimmed.to_string()))
}

fn map_stop_reason(stop_reason: Option<&str>) -> TurnStatus {
    let Some(raw) = stop_reason else {
        return TurnStatus::Completed;
    };
    match raw.trim().to_ascii_lowercase().as_str() {
        "error" => TurnStatus::Error,
        "aborted" | "cancelled" | "canceled" => TurnStatus::Cancelled,
        _ => TurnStatus::Completed,
    }
}

fn parse_pi_usage(raw: Option<&RawPiUsage>) -> Option<TokenUsage> {
    let u = raw?;
    let input_tokens = u.input.or(u.input_tokens_snake);
    let output_tokens = u.output.or(u.output_tokens_snake);
    let cache_read_tokens = u.cache_read.or(u.cache_read_input_tokens_snake);
    let total_tokens = u.total_tokens.or_else(|| {
        if input_tokens.is_some() || output_tokens.is_some() {
            Some(input_tokens.unwrap_or(0) + output_tokens.unwrap_or(0))
        } else {
            None
        }
    });
    if input_tokens.is_none()
        && output_tokens.is_none()
        && cache_read_tokens.is_none()
        && total_tokens.is_none()
    {
        return None;
    }
    Some(TokenUsage {
        input_tokens,
        output_tokens,
        cache_read_tokens,
        total_tokens,
    })
}

/// Resolves a branch of Pi v2/v3 tree-structured JSONL entries by walking `parentId` pointers
/// from `leaf_id` (or the latest entry with an `id` when `leaf_id` is `None`) back to the root.
/// Falls back to linear file order for v1 transcripts without `id` links or broken chains.
fn resolve_pi_branch<'a>(
    nodes: &'a [RawPiEntry],
    leaf_id_override: Option<&str>,
    session_header_id: Option<&str>,
) -> Vec<&'a RawPiEntry> {
    if nodes.is_empty() {
        return Vec::new();
    }

    let mut by_id: HashMap<&str, &'a RawPiEntry> = HashMap::new();
    let mut last_with_id: Option<&'a RawPiEntry> = None;
    for node in nodes {
        if let Some(id) = node.id.as_deref().filter(|s| !s.is_empty()) {
            by_id.insert(id, node);
            last_with_id = Some(node);
        }
    }

    let start = if let Some(target_leaf) = leaf_id_override {
        by_id.get(target_leaf).copied()
    } else {
        last_with_id
    };

    let Some(mut curr) = start else {
        return nodes.iter().collect();
    };

    let mut chain: Vec<&'a RawPiEntry> = Vec::new();
    let mut visited: HashSet<&str> = HashSet::new();

    while let Some(id) = curr.id.as_deref().filter(|s| !s.is_empty()) {
        if !visited.insert(id) {
            break;
        }
        chain.push(curr);
        let parent_id = curr.parent_id.as_deref().filter(|s| !s.is_empty());
        if parent_id.is_none() || parent_id == session_header_id {
            break;
        }
        if let Some(next) = parent_id.and_then(|pid| by_id.get(pid).copied()) {
            curr = next;
        } else {
            break;
        }
    }

    chain.reverse();
    let root_parent = chain
        .first()
        .and_then(|n| n.parent_id.as_deref())
        .filter(|s| !s.is_empty());
    let reached_root = root_parent.is_none() || root_parent == session_header_id;
    if reached_root || leaf_id_override.is_some() {
        chain
    } else {
        nodes.iter().collect()
    }
}

/// Returns all leaf node IDs present in a Pi v2/v3 tree JSONL file (ordered by file position).
/// Useful for inspecting multi-branch Pi trees restored from multi-head Huma sessions.
pub fn list_pi_tree_leaf_ids(file_path: &Path) -> AdapterResult<Vec<String>> {
    let raw_text = fs::read_to_string(file_path)?;
    let mut ordered_ids: Vec<String> = Vec::new();
    let mut parent_ids: HashSet<String> = HashSet::new();

    for line in raw_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<RawPiEntry>(trimmed) else {
            continue;
        };
        if entry.entry_type.as_deref() == Some("session") {
            continue;
        }
        if let Some(id) = entry.id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            ordered_ids.push(id.to_string());
        }
        if let Some(pid) = entry
            .parent_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            parent_ids.insert(pid.to_string());
        }
    }

    Ok(ordered_ids
        .into_iter()
        .filter(|id| !parent_ids.contains(id))
        .collect())
}

/// Parses a Pi JSONL session file along its active branch (latest leaf).
pub fn parse_pi_session_file(
    file_path: &Path,
    opts: &ExportOptions,
) -> AdapterResult<ParsedPiSession> {
    parse_pi_session_file_at_leaf(file_path, None, opts)
}

/// Parses a Pi JSONL session file walking a specific `leaf_id` (or the active latest leaf when `None`).
pub fn parse_pi_session_file_at_leaf(
    file_path: &Path,
    leaf_id: Option<&str>,
    opts: &ExportOptions,
) -> AdapterResult<ParsedPiSession> {
    let raw_text = fs::read_to_string(file_path)?;

    let mut session_id = extract_id_from_pi_filename(file_path);
    let mut session_header_id: Option<String> = None;
    let mut cwd: Option<String> = None;
    let mut parent_session: Option<String> = None;
    let mut explicit_name: Option<String> = None;
    let mut first_timestamp: Option<String> = None;
    let mut last_timestamp: Option<String> = None;
    let mut tree_nodes: Vec<RawPiEntry> = Vec::new();

    for line in raw_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<RawPiEntry>(trimmed) else {
            continue;
        };

        let ts = entry
            .timestamp
            .as_ref()
            .and_then(normalize_timestamp)
            .or_else(|| {
                entry
                    .message
                    .as_ref()
                    .and_then(|m| m.timestamp.as_ref())
                    .and_then(normalize_timestamp)
            });
        if let Some(ref t) = ts {
            if first_timestamp.is_none() {
                first_timestamp = Some(t.clone());
            }
            last_timestamp = Some(t.clone());
        }

        if entry.entry_type.as_deref() == Some("session") {
            if let Some(id) = entry.id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                session_id = id.to_string();
                session_header_id = Some(id.to_string());
            }
            if let Some(c) = entry.cwd.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                cwd = Some(c.to_string());
            }
            if let Some(ps) = entry
                .parent_session
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                parent_session = Some(ps.to_string());
            }
            continue;
        }

        if entry.entry_type.as_deref() == Some("session_info") {
            if let Some(name) = entry.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                explicit_name = Some(name.to_string());
            }
        }

        tree_nodes.push(entry);
    }

    let active_branch = resolve_pi_branch(&tree_nodes, leaf_id, session_header_id.as_deref());
    let mut models_set: BTreeSet<String> = BTreeSet::new();
    let mut turns: Vec<ExportedTurn> = Vec::new();
    let mut tool_call_index: HashMap<String, (usize, usize)> = HashMap::new();
    let mut active_model: Option<String> = None;
    let mut first_user_text: Option<String> = None;
    let mut seq: u64 = 0;

    for entry in active_branch {
        let ts = entry
            .timestamp
            .as_ref()
            .and_then(normalize_timestamp)
            .or_else(|| {
                entry
                    .message
                    .as_ref()
                    .and_then(|m| m.timestamp.as_ref())
                    .and_then(normalize_timestamp)
            });

        match entry.entry_type.as_deref() {
            Some("session_info") => {
                if let Some(name) = entry.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    explicit_name = Some(name.to_string());
                }
                continue;
            }
            Some("model_change") => {
                if let Some(next_model) =
                    format_model_label(entry.provider.as_deref(), entry.model_id.as_deref())
                {
                    models_set.insert(next_model.clone());
                    active_model = Some(next_model);
                }
                continue;
            }
            Some("compaction") | Some("branch_summary") => {
                if opts.include_system_messages {
                    if let Some(summary) = entry
                        .summary
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        seq += 1;
                        turns.push(ExportedTurn {
                            step_index: Some(seq),
                            role: TurnRole::System,
                            turn_type: if entry.entry_type.as_deref() == Some("compaction") {
                                TurnType::Checkpoint
                            } else {
                                TurnType::SystemEvent
                            },
                            content: summary.to_string(),
                            thinking: None,
                            tool_calls: Vec::new(),
                            model: None,
                            status: TurnStatus::Completed,
                            usage: None,
                            code_provenance: None,
                            created_at: ts.unwrap_or_else(now_iso),
                            native_turn_id: entry.id.clone(),
                            native_parent_turn_id: entry.parent_id.clone(),
                            metadata: None,
                        });
                    }
                }
                continue;
            }
            Some("custom_message") => {
                if opts.include_system_messages {
                    if let Some(ref c) = entry.content {
                        let txt = extract_text_from_json(c).trim().to_string();
                        if !txt.is_empty() {
                            seq += 1;
                            turns.push(ExportedTurn {
                                step_index: Some(seq),
                                role: TurnRole::System,
                                turn_type: TurnType::SystemEvent,
                                content: txt,
                                thinking: None,
                                tool_calls: Vec::new(),
                                model: None,
                                status: TurnStatus::Completed,
                                usage: None,
                                code_provenance: None,
                                created_at: ts.unwrap_or_else(now_iso),
                                native_turn_id: entry.id.clone(),
                                native_parent_turn_id: entry.parent_id.clone(),
                                metadata: None,
                            });
                        }
                    }
                }
                continue;
            }
            Some("message") => {}
            _ => continue,
        }

        let Some(ref msg) = entry.message else {
            continue;
        };

        match msg.role.as_deref() {
            Some("system") => {
                if opts.include_system_messages {
                    if let Some(ref c) = msg.content {
                        let txt = extract_text_from_json(c).trim().to_string();
                        if !txt.is_empty() {
                            seq += 1;
                            turns.push(ExportedTurn {
                                step_index: Some(seq),
                                role: TurnRole::System,
                                turn_type: TurnType::Message,
                                content: txt,
                                thinking: None,
                                tool_calls: Vec::new(),
                                model: None,
                                status: TurnStatus::Completed,
                                usage: None,
                                code_provenance: None,
                                created_at: ts.unwrap_or_else(now_iso),
                                native_turn_id: entry.id.clone(),
                                native_parent_turn_id: entry.parent_id.clone(),
                                metadata: None,
                            });
                        }
                    }
                }
                continue;
            }
            Some("toolResult") => {
                let out_text = msg
                    .content
                    .as_ref()
                    .map(|c| extract_text_from_json(c).trim().to_string())
                    .unwrap_or_default();
                let is_err = msg.is_error.unwrap_or(false);
                if let Some(ref call_id) = msg.tool_call_id {
                    if let Some(&(t_idx, tc_idx)) = tool_call_index.get(call_id) {
                        if let Some(turn) = turns.get_mut(t_idx) {
                            if let Some(tc) = turn.tool_calls.get_mut(tc_idx) {
                                if is_err {
                                    tc.error = Some(if out_text.is_empty() {
                                        "Tool execution error".to_string()
                                    } else {
                                        out_text.clone()
                                    });
                                } else if !out_text.is_empty() {
                                    tc.output = Some(Value::String(out_text.clone()));
                                }
                            }
                        }
                    }
                }
                if opts.include_tool_results && !out_text.is_empty() {
                    seq += 1;
                    turns.push(ExportedTurn {
                        step_index: Some(seq),
                        role: TurnRole::Tool,
                        turn_type: TurnType::ToolResult,
                        content: out_text,
                        thinking: None,
                        tool_calls: Vec::new(),
                        model: None,
                        status: if is_err {
                            TurnStatus::Error
                        } else {
                            TurnStatus::Completed
                        },
                        usage: None,
                        code_provenance: None,
                        created_at: ts.unwrap_or_else(now_iso),
                        native_turn_id: entry.id.clone(),
                        native_parent_turn_id: entry.parent_id.clone(),
                        metadata: None,
                    });
                }
                continue;
            }
            Some("user") | Some("assistant") => {}
            _ => continue,
        }

        let role = if msg.role.as_deref() == Some("user") {
            TurnRole::User
        } else {
            TurnRole::Assistant
        };

        let mut text_parts: Vec<String> = Vec::new();
        let mut thinking_parts: Vec<String> = Vec::new();
        let mut tool_calls: Vec<ToolCall> = Vec::new();

        match msg.content.as_ref() {
            Some(Value::String(s)) => {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    text_parts.push(trimmed.to_string());
                }
            }
            Some(Value::Array(blocks)) => {
                for block in blocks {
                    let Some(b) = block.as_object() else {
                        continue;
                    };
                    let b_type = b.get("type").and_then(Value::as_str).unwrap_or("");
                    match b_type {
                        "text" => {
                            if let Some(t) = b
                                .get("text")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            {
                                text_parts.push(t.to_string());
                            }
                        }
                        "thinking" => {
                            if let Some(t) = b
                                .get("thinking")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            {
                                thinking_parts.push(t.to_string());
                            }
                        }
                        "toolCall" | "tool_use" => {
                            if let Some(name) = b
                                .get("name")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            {
                                let id = b
                                    .get("id")
                                    .and_then(Value::as_str)
                                    .map(ToString::to_string);
                                let arguments = b
                                    .get("arguments")
                                    .or_else(|| b.get("input"))
                                    .cloned();
                                tool_calls.push(ToolCall {
                                    id,
                                    name: name.to_string(),
                                    arguments,
                                    output: None,
                                    error: None,
                                });
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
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

        let resolved_model = if role == TurnRole::Assistant {
            format_model_label(msg.provider.as_deref(), msg.model.as_deref())
                .or_else(|| active_model.clone())
        } else {
            None
        };
        if let Some(ref m) = resolved_model {
            models_set.insert(m.clone());
        }

        let usage = if role == TurnRole::Assistant {
            parse_pi_usage(msg.usage.as_ref())
        } else {
            None
        };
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
                tool_call_index.insert(cid.clone(), (turn_idx, tc_idx));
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
            model: resolved_model,
            status: if role == TurnRole::Assistant {
                map_stop_reason(msg.stop_reason.as_deref())
            } else {
                TurnStatus::Completed
            },
            usage,
            code_provenance: None,
            created_at: ts.unwrap_or_else(now_iso),
            native_turn_id: entry.id.clone(),
            native_parent_turn_id: entry.parent_id.clone(),
            metadata: None,
        });
    }

    let title = derive_session_title(
        &[explicit_name.as_deref(), first_user_text.as_deref()],
        "Pi",
        &session_id,
    );

    Ok(ParsedPiSession {
        session_id,
        file_path: file_path.to_path_buf(),
        cwd,
        parent_session,
        title,
        turns,
        models_used: models_set.into_iter().collect(),
        first_timestamp,
        last_timestamp,
    })
}

// ---------------------------------------------------------------------------
// Native Pi v3 Tree Writer (Single-Head + Multi-Head Native Branch Tree!)
// ---------------------------------------------------------------------------

fn fresh_short_tree_id(used_ids: &mut HashSet<String>) -> String {
    loop {
        let candidate = Uuid::new_v4().simple().to_string()[..8].to_string();
        if used_ids.insert(candidate.clone()) {
            return candidate;
        }
    }
}

fn is_synthetic_tool_placeholder(content: &str, tool_calls: &[ToolCall]) -> bool {
    if tool_calls.is_empty() {
        return false;
    }
    let trimmed = content.trim();
    (trimmed.starts_with("[Tool call") && trimmed.ends_with(']')) || trimmed == "[Thinking]"
}

/// Emits one `TurnObject` (user or assistant + any paired `toolResult` child nodes) into `lines`,
/// attaching the first node to `parent_id`, and returns the tail node ID for subsequent children.
fn emit_pi_turn(
    turn: &TurnObject,
    parent_id: Option<&str>,
    used_ids: &mut HashSet<String>,
    lines: &mut Vec<String>,
) -> AdapterResult<String> {
    let turn_ts_ms = parse_timestamp_ms(&turn.created_at)
        .unwrap_or_else(|| chrono::Utc::now().timestamp_millis());
    let entry_id = fresh_short_tree_id(used_ids);

    if turn.role == TurnRole::User {
        let line = serde_json::to_string(&json!({
            "type": "message",
            "id": entry_id,
            "parentId": parent_id,
            "timestamp": turn.created_at,
            "message": {
                "role": "user",
                "content": [{ "type": "text", "text": turn.content }],
                "timestamp": turn_ts_ms,
            }
        }))?;
        lines.push(line);
        return Ok(entry_id);
    }

    let mut blocks: Vec<Value> = Vec::new();
    if let Some(ref th) = turn.thinking {
        if !th.trim().is_empty() {
            blocks.push(json!({ "type": "thinking", "thinking": th }));
        }
    }
    if !turn.content.trim().is_empty()
        && !is_synthetic_tool_placeholder(&turn.content, &turn.tool_calls)
    {
        blocks.push(json!({ "type": "text", "text": turn.content }));
    }

    let mut emitted_calls: Vec<(String, &ToolCall)> = Vec::new();
    for tc in &turn.tool_calls {
        let call_id = tc
            .id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("call_{}", &Uuid::new_v4().simple().to_string()[..8]));
        blocks.push(json!({
            "type": "toolCall",
            "id": call_id,
            "name": tc.name,
            "arguments": tc.arguments.clone().unwrap_or_else(|| json!({})),
        }));
        emitted_calls.push((call_id, tc));
    }

    if blocks.is_empty() {
        blocks.push(json!({ "type": "text", "text": turn.content }));
    }

    let (provider, model) = split_model_label(turn.model.as_deref());
    let stop_reason = match turn.status {
        TurnStatus::Error => "error",
        TurnStatus::Cancelled => "aborted",
        _ => "stop",
    };

    let mut msg_map = Map::new();
    msg_map.insert("role".to_string(), Value::String("assistant".to_string()));
    msg_map.insert("content".to_string(), Value::Array(blocks));
    if let Some(p) = provider {
        msg_map.insert("provider".to_string(), Value::String(p));
    }
    if let Some(m) = model {
        msg_map.insert("model".to_string(), Value::String(m));
    }
    if let Some(ref usage) = turn.usage {
        let input = usage.input_tokens.unwrap_or(0);
        let output = usage.output_tokens.unwrap_or(0);
        let cache_read = usage.cache_read_tokens.unwrap_or(0);
        let total = usage.total_tokens.unwrap_or(input + output);
        msg_map.insert(
            "usage".to_string(),
            json!({
                "input": input,
                "output": output,
                "cacheRead": cache_read,
                "cacheWrite": 0,
                "totalTokens": total,
            }),
        );
    }
    msg_map.insert("stopReason".to_string(), Value::String(stop_reason.to_string()));
    msg_map.insert("timestamp".to_string(), json!(turn_ts_ms));

    lines.push(serde_json::to_string(&json!({
        "type": "message",
        "id": entry_id,
        "parentId": parent_id,
        "timestamp": turn.created_at,
        "message": Value::Object(msg_map),
    }))?);

    let mut tail_id = entry_id;
    for (call_id, tc) in emitted_calls {
        if tc.output.is_none() && tc.error.is_none() {
            continue;
        }
        let result_id = fresh_short_tree_id(used_ids);
        let result_text = if let Some(ref err) = tc.error {
            err.clone()
        } else if let Some(ref out) = tc.output {
            match out {
                Value::String(s) => s.clone(),
                other => serde_json::to_string(other).unwrap_or_default(),
            }
        } else {
            String::new()
        };
        lines.push(serde_json::to_string(&json!({
            "type": "message",
            "id": result_id,
            "parentId": tail_id,
            "timestamp": turn.created_at,
            "message": {
                "role": "toolResult",
                "toolCallId": call_id,
                "toolName": tc.name,
                "content": [{ "type": "text", "text": result_text }],
                "isError": tc.error.is_some(),
                "timestamp": turn_ts_ms,
            }
        }))?);
        tail_id = result_id;
    }

    Ok(tail_id)
}

/// Writes a native Pi v3 tree JSONL transcript atomically.
///
/// When `snapshot.extra_heads` is non-empty, writes **all heads into ONE Pi tree file**:
/// 1. Shared ancestor turns are emitted ONCE (`emitted_turn_tail[turn_hash] -> pi_node_id`).
/// 2. Each sibling head in `extra_heads` branches off its exact fork point (`parentId = pi_node_id(fork_turn)`).
/// 3. The primary head's divergent turns are emitted LAST so Pi's default active leaf resumes
///    the primary head while every sibling head is natively browsable via `/tree`!
pub fn write_pi_native_jsonl(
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

    let mut lines: Vec<String> = Vec::new();
    let mut used_ids: HashSet<String> = HashSet::new();

    lines.push(serde_json::to_string(&json!({
        "type": "session",
        "version": 3,
        "id": session_id,
        "timestamp": created_at,
        "cwd": target_cwd,
    }))?);

    let first_user_text = snapshot
        .turns
        .iter()
        .find(|t| t.role == TurnRole::User && !t.content.trim().is_empty())
        .map(|t| t.content.as_str());
    let trimmed_title = snapshot.session.title.trim();
    let should_emit_session_info = !trimmed_title.is_empty()
        && !is_generic_placeholder_title(trimmed_title)
        && !first_user_text.is_some_and(|u| is_redundant_prefix_title(trimmed_title, u));

    let mut tree_root_id: Option<String> = None;
    if should_emit_session_info {
        let info_id = fresh_short_tree_id(&mut used_ids);
        lines.push(serde_json::to_string(&json!({
            "type": "session_info",
            "id": info_id,
            "parentId": Value::Null,
            "timestamp": created_at,
            "name": trimmed_title,
        }))?);
        tree_root_id = Some(info_id);
    }

    let primary_turns: Vec<&TurnObject> = snapshot
        .turns
        .iter()
        .filter(|t| matches!(t.role, TurnRole::User | TurnRole::Assistant))
        .collect();

    if snapshot.extra_heads.is_empty() {
        // Single-head linear chain
        let mut prev_id = tree_root_id;
        for turn in primary_turns {
            let tail = emit_pi_turn(turn, prev_id.as_deref(), &mut used_ids, &mut lines)?;
            prev_id = Some(tail);
        }
    } else {
        // Multi-head native Pi tree restore!
        let mut emitted_turn_tail: HashMap<ContentHash, String> = HashMap::new();

        // Collect every turn_hash referenced by any extra head (either present in extra_head.turns,
        // listed in parent_turn_ids, or named in head.forked_from.turn_hash) to determine the shared trunk.
        let mut referenced_by_siblings: HashSet<ContentHash> = HashSet::new();
        for extra in &snapshot.extra_heads {
            if let Some(ref fork) = extra.head.forked_from {
                if let Some(ref th) = fork.turn_hash {
                    referenced_by_siblings.insert(th.clone());
                }
            }
            for t in &extra.turns {
                referenced_by_siblings.insert(t.turn_hash.clone());
                for p in &t.parent_turn_ids {
                    referenced_by_siblings.insert(p.clone());
                }
            }
        }

        let last_shared_idx: Option<usize> = primary_turns
            .iter()
            .enumerate()
            .rev()
            .find(|(_, t)| referenced_by_siblings.contains(&t.turn_hash))
            .map(|(i, _)| i);

        // 1. Emit shared trunk of primary head up through the deepest fork/shared turn once
        let mut primary_cursor = tree_root_id.clone();
        let trunk_end = last_shared_idx.map(|i| i + 1).unwrap_or(0);
        for turn in &primary_turns[..trunk_end] {
            if let Some(existing) = emitted_turn_tail.get(&turn.turn_hash) {
                primary_cursor = Some(existing.clone());
                continue;
            }
            let parent_id = turn
                .parent_turn_ids
                .iter()
                .find_map(|p| emitted_turn_tail.get(p).cloned())
                .or_else(|| primary_cursor.clone());
            let tail = emit_pi_turn(turn, parent_id.as_deref(), &mut used_ids, &mut lines)?;
            emitted_turn_tail.insert(turn.turn_hash.clone(), tail.clone());
            primary_cursor = Some(tail);
        }

        // 2. Emit every sibling head in `extra_heads` branching off its fork point
        let mut emitted_sibling_nodes = false;
        for extra in &snapshot.extra_heads {
            let fork_parent_node = extra
                .head
                .forked_from
                .as_ref()
                .and_then(|f| f.turn_hash.as_ref())
                .and_then(|h| emitted_turn_tail.get(h).cloned());

            let mut branch_cursor = fork_parent_node.clone().or_else(|| tree_root_id.clone());
            let mut emitted_on_this_branch = false;

            for turn in &extra.turns {
                if !matches!(turn.role, TurnRole::User | TurnRole::Assistant) {
                    continue;
                }
                if let Some(existing) = emitted_turn_tail.get(&turn.turn_hash) {
                    branch_cursor = Some(existing.clone());
                    continue;
                }
                let parent_id = turn
                    .parent_turn_ids
                    .iter()
                    .find_map(|p| emitted_turn_tail.get(p).cloned())
                    .or_else(|| {
                        if !emitted_on_this_branch {
                            fork_parent_node.clone().or_else(|| branch_cursor.clone())
                        } else {
                            branch_cursor.clone()
                        }
                    });
                let tail = emit_pi_turn(turn, parent_id.as_deref(), &mut used_ids, &mut lines)?;
                emitted_turn_tail.insert(turn.turn_hash.clone(), tail.clone());
                branch_cursor = Some(tail);
                emitted_on_this_branch = true;
                emitted_sibling_nodes = true;
            }
        }

        // 3. Emit primary head's remaining divergent turns LAST so Pi's default active leaf is primary
        let mut emitted_primary_tail = false;
        for turn in &primary_turns[trunk_end..] {
            if let Some(existing) = emitted_turn_tail.get(&turn.turn_hash) {
                primary_cursor = Some(existing.clone());
                continue;
            }
            let parent_id = turn
                .parent_turn_ids
                .iter()
                .find_map(|p| emitted_turn_tail.get(p).cloned())
                .or_else(|| primary_cursor.clone());
            let tail = emit_pi_turn(turn, parent_id.as_deref(), &mut used_ids, &mut lines)?;
            emitted_turn_tail.insert(turn.turn_hash.clone(), tail.clone());
            primary_cursor = Some(tail);
            emitted_primary_tail = true;
        }

        // If primary head had no divergent turns after the shared trunk while sibling heads did,
        // append a lightweight `session_info` anchor pointing to `primary_cursor` so Pi's active
        // leaf still resolves to the primary head without adding any synthetic turns.
        if emitted_sibling_nodes && !emitted_primary_tail {
            let anchor_id = fresh_short_tree_id(&mut used_ids);
            let anchor_ts = snapshot
                .snapshot
                .created_at
                .trim()
                .is_empty()
                .then(now_iso)
                .unwrap_or_else(|| snapshot.snapshot.created_at.clone());
            let mut anchor = json!({
                "type": "session_info",
                "id": anchor_id,
                "parentId": primary_cursor,
                "timestamp": anchor_ts,
            });
            if should_emit_session_info {
                anchor["name"] = Value::String(trimmed_title.to_string());
            }
            lines.push(serde_json::to_string(&anchor)?);
        }
    }

    let mut payload = lines.join("\n");
    payload.push('\n');
    atomic_write_file(target_file, payload.as_bytes())
}

#[async_trait::async_trait]
impl HarnessAdapter for PiAdapter {
    fn id(&self) -> HarnessId {
        HarnessId::Pi
    }

    fn display_name(&self) -> &'static str {
        "Pi Coding Agent"
    }

    async fn detect(&self, env: &AdapterEnv) -> AdapterResult<HarnessDetection> {
        let (pi_dir, agent_dir, sessions_dir) = self.resolve_dirs(env);
        if !env.is_tcc_protected(&sessions_dir) && sessions_dir.is_dir() {
            return Ok(HarnessDetection {
                harness: self.id(),
                display_name: self.display_name().to_string(),
                detected: true,
                data_dir: Some(sessions_dir),
                details: None,
            });
        }
        if !env.is_tcc_protected(&agent_dir) && agent_dir.is_dir() {
            return Ok(HarnessDetection {
                harness: self.id(),
                display_name: self.display_name().to_string(),
                detected: true,
                data_dir: Some(agent_dir),
                details: None,
            });
        }
        if !env.is_tcc_protected(&pi_dir) && pi_dir.is_dir() {
            return Ok(HarnessDetection {
                harness: self.id(),
                display_name: self.display_name().to_string(),
                detected: true,
                data_dir: Some(pi_dir),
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
            let Ok(parsed) = parse_pi_session_file(&file_path, &default_opts) else {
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
                parent_conversation_id: parsed.parent_session,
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
        let mut matched: Option<ParsedPiSession> = None;

        for file_path in self.find_all_session_files(&env) {
            let Ok(parsed) = parse_pi_session_file(&file_path, opts) else {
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
            tags: vec!["pi".to_string()],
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
        if opts.mode == RestoreMode::Handoff || opts.dry_run {
            return create_handoff_restore(
                self.id(),
                self.display_name(),
                snapshot,
                opts,
                None::<fn(&Path, &Path) -> String>,
                Some("pi"),
            );
        }

        let (_, _, sessions_dir) = self.resolve_dirs(&env);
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
            if snapshot.head.harness == HarnessId::Pi {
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
                        "Pi session file already exists at \"{}\". Pass force to overwrite it safely.",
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

        let launch_command = format!(
            "cd {} && pi --session {}",
            shell_quote_double(&target_cwd_str),
            shell_quote_double(&target_file.to_string_lossy())
        );
        let branch_summary_note = if snapshot.extra_heads.is_empty() {
            format!(
                "Wrote native Pi Coding Agent tree transcript ({} turn(s)) to: {}",
                snapshot.turns.len(),
                target_file.display()
            )
        } else {
            format!(
                "Wrote native multi-branch Pi Coding Agent tree ({} head(s), {} primary turn(s)) to: {}",
                snapshot.extra_heads.len() + 1,
                snapshot.turns.len(),
                target_file.display()
            )
        };
        let instructions = format!(
            "{branch_summary_note}\nResume natively with: {launch_command} (or interactively via `pi -r` and `/tree`)"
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

#[cfg(test)]
mod tests {
    use super::*;
    use huma_core::hlc::Hlc;
    use huma_core::ids::{HeadId, OrgId, ProjectId, SessionId};
    use huma_core::model::{
        HeadStatus, Session, SessionHead, SessionVisibility, SnapshotKind, SnapshotObject,
    };
    use tempfile::TempDir;

    fn make_pi_test_snapshot(title: &str, user_text: &str) -> HydratedHeadSnapshot {
        let session_id = SessionId::new_random_v7();
        let head_id = HeadId::new("pc-a", HarnessId::Antigravity, "main");
        let snap_hash = ContentHash::parse("a".repeat(64)).unwrap();
        let created_at = "2026-12-05T10:00:00.000Z".to_string();
        let hlc = Hlc::zero([0u8; 8]);
        let mut turns = Vec::new();
        if !user_text.is_empty() {
            turns.push(TurnObject {
                turn_hash: ContentHash::parse("b".repeat(64)).unwrap(),
                session_id,
                parent_turn_ids: Vec::new(),
                seq_hint: 0,
                step_index: Some(0),
                role: TurnRole::User,
                turn_type: TurnType::Message,
                source_harness: HarnessId::Antigravity,
                source_device: "pc-a".to_string(),
                model: None,
                status: TurnStatus::Completed,
                code_provenance: None,
                usage: None,
                content: user_text.to_string(),
                thinking: None,
                tool_calls: Vec::new(),
                pack_hash: None,
                dlp_redactions: 0,
                created_at: created_at.clone(),
                hlc,
                metadata: None,
            });
        }
        HydratedHeadSnapshot {
            session: Session {
                session_id,
                org_id: OrgId::local(),
                project_id: ProjectId::new("git-1111222233334444").unwrap(),
                display_slug: "test-session".to_string(),
                title: title.to_string(),
                title_hlc: hlc,
                origin_harness: HarnessId::Antigravity,
                origin_conversation_id: Some("863d58a8-1111-2222-3333-444455556666".to_string()),
                origin_device_id: "pc-a".to_string(),
                visibility: SessionVisibility::Private,
                visibility_hlc: hlc,
                archived: false,
                archived_hlc: hlc,
                created_at: created_at.clone(),
                updated_hlc: hlc,
            },
            head: SessionHead {
                session_id,
                head_id: head_id.clone(),
                owner_device_id: "pc-a".to_string(),
                owner_actor_id: None,
                harness: HarnessId::Antigravity,
                source_conversation_id: Some("863d58a8-1111-2222-3333-444455556666".to_string()),
                head_snapshot_hash: Some(snap_hash.clone()),
                tip_turn_hash: None,
                forked_from: None,
                status: HeadStatus::Active,
                turn_count: turns.len() as u64,
                artifact_count: 0,
                has_native_mirror: false,
                native_mirror_hydrated: false,
                native_mirror_redacted: false,
                last_turn_at: Some(created_at.clone()),
                updated_hlc: hlc,
            },
            snapshot: SnapshotObject {
                snapshot_hash: snap_hash,
                session_id,
                head_id,
                parent_snapshot_hash: None,
                tip_turn_hash: None,
                snapshot_kind: SnapshotKind::HeadLatest,
                checkpoint_name: None,
                context_blob_sha256: None,
                artifacts: Vec::new(),
                pack_hash: None,
                created_at,
                hlc,
            },
            turns,
            artifacts: Vec::new(),
            context_markdown: None,
            extra_heads: Vec::new(),
        }
    }

    fn read_jsonl_values(path: &Path) -> Vec<Value> {
        fs::read_to_string(path)
            .unwrap()
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .collect()
    }

    #[test]
    fn write_pi_native_jsonl_omits_session_info_for_placeholder_and_prefix_titles() {
        let tmp = TempDir::new().unwrap();

        // 1. Generic placeholder title -> omit session_info
        let placeholder_file = tmp.path().join("placeholder.jsonl");
        let snap_placeholder = make_pi_test_snapshot(
            "Antigravity Session 863d58a8",
            "Investigate SQLite lock timeout in sync worker",
        );
        write_pi_native_jsonl(&placeholder_file, "sid-1", "/tmp/proj", &snap_placeholder).unwrap();
        let placeholder_rows = read_jsonl_values(&placeholder_file);
        assert!(
            !placeholder_rows
                .iter()
                .any(|v| v.get("type").and_then(Value::as_str) == Some("session_info")),
            "placeholder title must omit session_info: {placeholder_rows:?}"
        );
        assert_eq!(placeholder_rows[1]["parentId"], Value::Null);

        // 2. Redundant first-user-message prefix title (with ellipsis) -> omit session_info
        let prefix_file = tmp.path().join("prefix.jsonl");
        let snap_prefix = make_pi_test_snapshot(
            "Investigate SQLite lock timeout…",
            "Investigate   SQLite\nlock timeout in sync worker",
        );
        write_pi_native_jsonl(&prefix_file, "sid-2", "/tmp/proj", &snap_prefix).unwrap();
        let prefix_rows = read_jsonl_values(&prefix_file);
        assert!(
            !prefix_rows
                .iter()
                .any(|v| v.get("type").and_then(Value::as_str) == Some("session_info")),
            "redundant prefix title must omit session_info: {prefix_rows:?}"
        );

        // 3. Empty title -> omit session_info
        let empty_file = tmp.path().join("empty.jsonl");
        let snap_empty = make_pi_test_snapshot("   ", "Hello Pi");
        write_pi_native_jsonl(&empty_file, "sid-3", "/tmp/proj", &snap_empty).unwrap();
        let empty_rows = read_jsonl_values(&empty_file);
        assert!(!empty_rows
            .iter()
            .any(|v| v.get("type").and_then(Value::as_str) == Some("session_info")));

        // 4. Genuine distinct explicit/summary title -> emit session_info with `name`
        let distinct_file = tmp.path().join("distinct.jsonl");
        let snap_distinct = make_pi_test_snapshot(
            "Fix Antigravity Session Sync",
            "Please check why mirrored conversations disappear after restart",
        );
        write_pi_native_jsonl(&distinct_file, "sid-4", "/tmp/proj", &snap_distinct).unwrap();
        let distinct_rows = read_jsonl_values(&distinct_file);
        let info = distinct_rows
            .iter()
            .find(|v| v.get("type").and_then(Value::as_str) == Some("session_info"))
            .expect("distinct explicit title must emit session_info");
        assert_eq!(
            info.get("name").and_then(Value::as_str),
            Some("Fix Antigravity Session Sync")
        );
        assert_eq!(distinct_rows[2]["parentId"], info["id"]);
    }
}
