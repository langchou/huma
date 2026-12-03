use crate::generic::triage::{
    infer_mime_type, is_junk_directory_name, should_include_artifact, ResolvedTriagePolicy,
};
use crate::generic::utils::{
    collapse_whitespace, normalize_timestamp_str, now_iso, truncate_with_char_count_suffix,
    truncate_with_ellipsis,
};
use crate::types::{ExportOptions, ExportedArtifact, ExportedTurn};
use huma_core::ids::HarnessId;
use huma_core::model::{
    ArtifactKind, TokenUsage, ToolCall, TurnObject, TurnRole, TurnStatus, TurnType,
};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::sync::OnceLock;

const DEFAULT_MAX_TOOL_ARG_CHARS: usize = 1500;

#[derive(Debug, Deserialize)]
struct RawAntigravityToolCall {
    id: Option<String>,
    name: Option<String>,
    args: Option<Map<String, Value>>,
}

#[derive(Debug, Deserialize)]
struct RawAntigravityTranscriptEntry {
    step_index: Option<i64>,
    source: Option<String>,
    #[serde(rename = "type")]
    entry_type: Option<String>,
    status: Option<String>,
    created_at: Option<String>,
    model: Option<String>,
    content: Option<String>,
    thinking: Option<String>,
    error: Option<String>,
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    cache_read_tokens: Option<u64>,
    tool_calls: Option<Vec<RawAntigravityToolCall>>,
    truncated_fields: Option<Vec<String>>,
}

#[derive(Debug, Clone)]
pub struct ParsedTranscriptResult {
    pub turns: Vec<ExportedTurn>,
    pub first_user_prompt: Option<String>,
    pub models_used: Vec<String>,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
    pub total_cache_read_tokens: u64,
    pub first_timestamp: Option<String>,
    pub last_timestamp: Option<String>,
    pub raw_line_count: usize,
}

fn user_request_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?is)<USER_REQUEST>\s*([\s\S]*?)\s*</USER_REQUEST>")
            .expect("valid USER_REQUEST regex")
    })
}

/// Extracts clean user request content from Antigravity's `<USER_REQUEST>...</USER_REQUEST>` wrapper.
pub fn extract_clean_user_content(raw: &str) -> String {
    if let Some(caps) = user_request_regex().captures(raw) {
        if let Some(m) = caps.get(1) {
            return m.as_str().trim().to_string();
        }
    }
    raw.trim().to_string()
}

fn map_status(raw: Option<&str>, is_error: bool) -> TurnStatus {
    if is_error {
        return TurnStatus::Error;
    }
    match raw
        .unwrap_or("")
        .trim()
        .to_ascii_uppercase()
        .as_str()
    {
        "ERROR" | "FAILED" => TurnStatus::Error,
        "CANCELLED" | "CANCELED" => TurnStatus::Cancelled,
        "RUNNING" | "IN_PROGRESS" | "PENDING" => TurnStatus::InProgress,
        _ => TurnStatus::Completed,
    }
}

fn looks_like_number(s: &str) -> bool {
    let s = s.strip_prefix('-').unwrap_or(s);
    if s.is_empty() {
        return false;
    }
    let mut parts = s.split('.');
    let Some(int_part) = parts.next() else {
        return false;
    };
    if int_part.is_empty() || !int_part.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    match parts.next() {
        None => true,
        Some(frac) => {
            !frac.is_empty()
                && frac.bytes().all(|b| b.is_ascii_digit())
                && parts.next().is_none()
        }
    }
}

fn parse_tool_arg_value(value: &Value, max_chars: usize) -> Value {
    let Some(s) = value.as_str() else {
        return value.clone();
    };
    let trimmed = s.trim();
    let mut parsed = value.clone();
    if (trimmed.starts_with('"') && trimmed.ends_with('"'))
        || (trimmed.starts_with('{') && trimmed.ends_with('}'))
        || (trimmed.starts_with('[') && trimmed.ends_with(']'))
        || trimmed == "true"
        || trimmed == "false"
        || looks_like_number(trimmed)
    {
        if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
            parsed = v;
        }
    }

    if let Value::String(ref ps) = parsed {
        if ps.chars().count() > max_chars {
            return Value::String(truncate_with_char_count_suffix(ps, max_chars));
        }
    }
    parsed
}

fn normalize_tool_calls(
    raw_calls: Option<&[RawAntigravityToolCall]>,
    max_chars: usize,
) -> Vec<ToolCall> {
    let Some(calls) = raw_calls else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for call in calls {
        let Some(name) = call.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let arguments = call.args.as_ref().map(|args_map| {
            let mut normalized = Map::new();
            for (k, v) in args_map {
                normalized.insert(k.clone(), parse_tool_arg_value(v, max_chars));
            }
            Value::Object(normalized)
        });
        out.push(ToolCall {
            id: call.id.clone(),
            name: name.to_string(),
            arguments,
            output: None,
            error: None,
        });
    }
    out
}

fn compute_stable_turn_id(
    harness: HarnessId,
    conversation_id: &str,
    step_index: Option<i64>,
    line_index: usize,
    raw_type: &str,
    created_at: &str,
) -> String {
    let payload = serde_json::json!({
        "harness": harness.as_str(),
        "conversationId": conversation_id,
        "stepIndex": step_index,
        "lineIndex": line_index,
        "type": raw_type,
        "createdAt": created_at,
    })
    .to_string();
    let digest = Sha256::digest(payload.as_bytes());
    hex::encode(digest)[..16].to_string()
}

/// Parses Antigravity / `agy-cli` `transcript.jsonl` + `transcript_full.jsonl` files,
/// hydrating `truncated_fields` (`content`/`thinking`) by matching 0-based line index.
pub fn parse_antigravity_transcript_files(
    brain_conv_dir: &Path,
    conversation_id: &str,
    opts: &ExportOptions,
    harness: HarnessId,
) -> ParsedTranscriptResult {
    let logs_dir = brain_conv_dir.join(".system_generated").join("logs");
    let compact_candidates = [
        logs_dir.join("transcript.jsonl"),
        logs_dir.join("transcript_full.jsonl"),
        brain_conv_dir.join("transcript_full.jsonl"),
        brain_conv_dir.join("transcript.jsonl"),
    ];
    let Some(compact_path) = compact_candidates.into_iter().find(|p| p.is_file()) else {
        return ParsedTranscriptResult {
            turns: Vec::new(),
            first_user_prompt: None,
            models_used: Vec::new(),
            total_input_tokens: 0,
            total_output_tokens: 0,
            total_cache_read_tokens: 0,
            first_timestamp: None,
            last_timestamp: None,
            raw_line_count: 0,
        };
    };

    let full_path = if logs_dir.join("transcript_full.jsonl").is_file() {
        logs_dir.join("transcript_full.jsonl")
    } else {
        brain_conv_dir.join("transcript_full.jsonl")
    };

    let compact_raw = match fs::read_to_string(&compact_path) {
        Ok(s) => s,
        Err(_) => {
            return ParsedTranscriptResult {
                turns: Vec::new(),
                first_user_prompt: None,
                models_used: Vec::new(),
                total_input_tokens: 0,
                total_output_tokens: 0,
                total_cache_read_tokens: 0,
                first_timestamp: None,
                last_timestamp: None,
                raw_line_count: 0,
            }
        }
    };
    let compact_lines: Vec<&str> = compact_raw.split('\n').collect();
    let mut full_lines_cache: Option<Vec<String>> = None;

    let mut get_full_entry = |line_idx: usize| -> Option<RawAntigravityTranscriptEntry> {
        let lines = full_lines_cache.get_or_insert_with(|| {
            if full_path != compact_path && full_path.is_file() {
                fs::read_to_string(&full_path)
                    .map(|s| s.split('\n').map(ToString::to_string).collect())
                    .unwrap_or_default()
            } else {
                Vec::new()
            }
        });
        let raw = lines.get(line_idx)?.trim();
        if raw.is_empty() {
            return None;
        }
        serde_json::from_str::<RawAntigravityTranscriptEntry>(raw).ok()
    };

    let mut turns = Vec::new();
    let mut models_set: BTreeSet<String> = BTreeSet::new();
    let mut first_user_prompt: Option<String> = None;
    let mut total_input_tokens = 0u64;
    let mut total_output_tokens = 0u64;
    let mut total_cache_read_tokens = 0u64;
    let mut first_timestamp: Option<String> = None;
    let mut last_timestamp: Option<String> = None;
    let mut raw_line_count = 0usize;

    for (line_idx, raw_line) in compact_lines.iter().enumerate() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        raw_line_count += 1;

        let Ok(mut entry) = serde_json::from_str::<RawAntigravityTranscriptEntry>(trimmed) else {
            // Tolerate partially written trailing lines from live conversations
            continue;
        };

        let raw_type = entry
            .entry_type
            .as_deref()
            .unwrap_or("")
            .trim()
            .to_ascii_uppercase();
        let truncated = entry.truncated_fields.as_deref().unwrap_or(&[]);

        let needs_content = truncated.iter().any(|f| f == "content");
        let needs_thinking = truncated.iter().any(|f| f == "thinking");
        if needs_content || needs_thinking {
            if let Some(full_entry) = get_full_entry(line_idx) {
                if needs_content {
                    if let Some(full_content) = full_entry.content {
                        entry.content = Some(full_content);
                    }
                }
                if needs_thinking {
                    if let Some(full_thinking) = full_entry.thinking {
                        entry.thinking = Some(full_thinking);
                    }
                }
            }
        }

        if raw_type == "GENERIC" && !opts.include_tool_results {
            continue;
        }
        if raw_type == "SYSTEM_MESSAGE" && !opts.include_system_messages {
            continue;
        }

        let mut content = entry.content.unwrap_or_default();
        let mut is_error = false;
        let has_tools = entry.tool_calls.as_ref().is_some_and(|c| !c.is_empty());

        let (role, turn_type) = if raw_type == "USER_INPUT"
            || entry.source.as_deref() == Some("USER_EXPLICIT")
        {
            content = extract_clean_user_content(&content);
            if first_user_prompt.is_none() && !content.is_empty() {
                first_user_prompt = Some(content.clone());
            }
            (TurnRole::User, TurnType::Message)
        } else if raw_type == "PLANNER_RESPONSE" {
            let trimmed_content = content.trim().to_string();
            let tt = if !trimmed_content.is_empty() {
                TurnType::Message
            } else if has_tools {
                TurnType::ToolCall
            } else {
                TurnType::Message
            };
            content = trimmed_content;
            (TurnRole::Assistant, tt)
        } else if raw_type == "CHECKPOINT" {
            content = content.trim().to_string();
            (TurnRole::System, TurnType::Checkpoint)
        } else if raw_type == "ERROR_MESSAGE" {
            is_error = true;
            content = entry.error.unwrap_or(content).trim().to_string();
            (TurnRole::System, TurnType::SystemEvent)
        } else if raw_type == "GENERIC" {
            content = content.trim().to_string();
            (TurnRole::Tool, TurnType::ToolResult)
        } else {
            content = content.trim().to_string();
            (TurnRole::System, TurnType::SystemEvent)
        };

        let tool_calls = normalize_tool_calls(entry.tool_calls.as_deref(), DEFAULT_MAX_TOOL_ARG_CHARS);
        let thinking = entry
            .thinking
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        if content.is_empty() && thinking.is_none() && tool_calls.is_empty() {
            continue;
        }

        let created_at = entry
            .created_at
            .as_deref()
            .and_then(normalize_timestamp_str)
            .unwrap_or_else(now_iso);
        if first_timestamp.is_none() {
            first_timestamp = Some(created_at.clone());
        }
        last_timestamp = Some(created_at.clone());

        if let Some(ref m) = entry.model {
            if !m.trim().is_empty() {
                models_set.insert(m.trim().to_string());
            }
        }

        let usage = if entry.input_tokens.is_some()
            || entry.output_tokens.is_some()
            || entry.cache_read_tokens.is_some()
        {
            let inp = entry.input_tokens.unwrap_or(0);
            let outp = entry.output_tokens.unwrap_or(0);
            let cache = entry.cache_read_tokens.unwrap_or(0);
            total_input_tokens += inp;
            total_output_tokens += outp;
            total_cache_read_tokens += cache;
            Some(TokenUsage {
                input_tokens: entry.input_tokens,
                output_tokens: entry.output_tokens,
                cache_read_tokens: entry.cache_read_tokens,
                total_tokens: Some(inp + outp),
            })
        } else {
            None
        };

        let step_index = entry.step_index.and_then(|s| u64::try_from(s).ok());
        let native_turn_id = compute_stable_turn_id(
            harness,
            conversation_id,
            entry.step_index,
            line_idx,
            if raw_type.is_empty() {
                "UNKNOWN"
            } else {
                &raw_type
            },
            &created_at,
        );

        turns.push(ExportedTurn {
            step_index,
            role,
            turn_type,
            content,
            thinking,
            tool_calls,
            model: entry.model,
            status: map_status(entry.status.as_deref(), is_error),
            usage,
            code_provenance: None,
            created_at,
            native_turn_id: Some(native_turn_id),
            native_parent_turn_id: None,
            metadata: Some(serde_json::json!({
                "antigravityType": raw_type,
                "antigravitySource": entry.source,
            })),
        });
    }

    ParsedTranscriptResult {
        turns,
        first_user_prompt,
        models_used: models_set.into_iter().collect(),
        total_input_tokens,
        total_output_tokens,
        total_cache_read_tokens,
        first_timestamp,
        last_timestamp,
        raw_line_count,
    }
}

fn is_excluded_brain_entry(name: &str, is_dir: bool) -> bool {
    if name.starts_with('.') {
        return true;
    }
    if name.ends_with(".metadata.json") {
        return true;
    }
    if is_dir && is_junk_directory_name(name) {
        return true;
    }
    false
}

fn read_metadata_sidecar_summary(abs_file: &Path) -> Option<String> {
    let mut os = abs_file.as_os_str().to_os_string();
    os.push(".metadata.json");
    let sidecar = Path::new(&os);
    if !sidecar.is_file() {
        return None;
    }
    let raw = fs::read_to_string(sidecar).ok()?;
    let val: Value = serde_json::from_str(&raw).ok()?;
    val.get("summary")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

/// Collects triaged user artifacts from `<brain_conv_dir>`, skipping dotfiles, `*.metadata.json`
/// sidecars (whose `summary` is attached to the primary artifact), junk directories, media/archives,
/// and oversized non-essential files before reading file bodies into RAM.
pub fn collect_antigravity_artifacts(
    brain_conv_dir: &Path,
    triage_policy: &ResolvedTriagePolicy,
) -> Vec<ExportedArtifact> {
    if !brain_conv_dir.is_dir() {
        return Vec::new();
    }
    let mut artifacts = Vec::new();
    walk_brain_artifacts(brain_conv_dir, "", triage_policy, &mut artifacts);
    artifacts.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
    artifacts
}

fn walk_brain_artifacts(
    current_dir: &Path,
    rel_prefix: &str,
    triage_policy: &ResolvedTriagePolicy,
    out: &mut Vec<ExportedArtifact>,
) {
    let Ok(read_dir) = fs::read_dir(current_dir) else {
        return;
    };
    for entry in read_dir.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_dir = ft.is_dir();
        if is_excluded_brain_entry(&name, is_dir) {
            continue;
        }
        let abs_path = entry.path();
        let rel_path = if rel_prefix.is_empty() {
            name.clone()
        } else {
            format!("{rel_prefix}/{name}")
        };

        if is_dir {
            walk_brain_artifacts(&abs_path, &rel_path, triage_policy, out);
        } else if ft.is_file() {
            let Ok(meta) = fs::metadata(&abs_path) else {
                continue;
            };
            if !should_include_artifact(&rel_path, Some(meta.len()), triage_policy) {
                continue;
            }
            let Ok(bytes) = fs::read(&abs_path) else {
                continue;
            };
            out.push(ExportedArtifact {
                relative_path: rel_path,
                artifact_kind: ArtifactKind::User,
                bytes,
                mime_type: infer_mime_type(&name),
                summary: read_metadata_sidecar_summary(&abs_path),
            });
        }
    }
}

pub fn synthesize_antigravity_context(
    harness: HarnessId,
    title: &str,
    conversation_id: &str,
    project_path: Option<&str>,
    transcript: &ParsedTranscriptResult,
    user_artifacts: &[ExportedArtifact],
) -> String {
    let mut lines = vec![
        format!("# {title}"),
        String::new(),
        format!("- **Source Harness**: `{}`", harness.as_str()),
        format!("- **Conversation ID**: `{conversation_id}`"),
    ];
    if let Some(pp) = project_path {
        lines.push(format!("- **Workspace**: `{pp}`"));
    }
    if !transcript.models_used.is_empty() {
        let models: Vec<String> = transcript
            .models_used
            .iter()
            .map(|m| format!("`{m}`"))
            .collect();
        lines.push(format!("- **Models**: {}", models.join(", ")));
    }
    lines.push(format!("- **Captured Turns**: {}", transcript.turns.len()));
    if transcript.total_input_tokens > 0 || transcript.total_output_tokens > 0 {
        lines.push(format!(
            "- **Token Usage**: input={}, output={}, cache_read={}",
            transcript.total_input_tokens,
            transcript.total_output_tokens,
            transcript.total_cache_read_tokens
        ));
    }

    if let Some(latest_cp) = transcript
        .turns
        .iter()
        .rev()
        .find(|t| t.turn_type == TurnType::Checkpoint && !t.content.trim().is_empty())
    {
        lines.push(String::new());
        lines.push("## Latest Compaction Summary".to_string());
        lines.push(String::new());
        lines.push(truncate_with_ellipsis(&latest_cp.content, 2400));
    }

    let user_turns: Vec<(usize, &ExportedTurn)> = transcript
        .turns
        .iter()
        .enumerate()
        .filter(|(_, t)| t.role == TurnRole::User && !t.content.trim().is_empty())
        .collect();
    if !user_turns.is_empty() {
        lines.push(String::new());
        lines.push("## User Requests".to_string());
        let start = user_turns.len().saturating_sub(10);
        for (idx, u) in &user_turns[start..] {
            let compact = collapse_whitespace(&u.content);
            let short = truncate_with_ellipsis(&compact, 240);
            let seq = u.step_index.unwrap_or((*idx as u64) + 1);
            lines.push(format!("- [#{seq:04}] {short}"));
        }
    }

    if let Some(last_reply) = transcript.turns.iter().rev().find(|t| {
        t.role == TurnRole::Assistant
            && t.turn_type == TurnType::Message
            && !t.content.trim().is_empty()
    }) {
        lines.push(String::new());
        lines.push("## Latest Assistant Response".to_string());
        lines.push(String::new());
        lines.push(truncate_with_ellipsis(&last_reply.content, 1600));
    }

    if !user_artifacts.is_empty() {
        lines.push(String::new());
        lines.push("## Artifacts".to_string());
        for art in user_artifacts {
            if let Some(ref summary) = art.summary {
                lines.push(format!("- `{}` — {summary}", art.relative_path));
            } else {
                lines.push(format!("- `{}` ({} B)", art.relative_path, art.bytes.len()));
            }
        }
    }

    lines.push(String::new());
    lines.join("\n")
}

/// Serializes canonical v2 `TurnObject`s into Antigravity's `transcript.jsonl` format
/// (used by `agy_cli` cross-harness restore when no native `.db`/`.pb` exists).
pub fn serialize_turns_to_antigravity_jsonl(turns: &[TurnObject]) -> String {
    let mut lines = Vec::new();
    let mut step_index: u64 = 0;

    for turn in turns {
        if turn.role == TurnRole::User {
            let rec = serde_json::json!({
                "step_index": step_index,
                "source": "USER_EXPLICIT",
                "type": "USER_INPUT",
                "status": "DONE",
                "created_at": turn.created_at,
                "content": format!("<USER_REQUEST>\n{}\n</USER_REQUEST>", turn.content),
            });
            if let Ok(line) = serde_json::to_string(&rec) {
                lines.push(line);
            }
            step_index += 1;
            continue;
        }

        if turn.role == TurnRole::Assistant {
            let status = match turn.status {
                TurnStatus::Error => "ERROR",
                TurnStatus::Cancelled => "CANCELLED",
                _ => "DONE",
            };
            let mut rec = Map::new();
            rec.insert("step_index".into(), Value::from(step_index));
            rec.insert("source".into(), Value::String("MODEL".into()));
            rec.insert("type".into(), Value::String("PLANNER_RESPONSE".into()));
            rec.insert("status".into(), Value::String(status.into()));
            rec.insert("created_at".into(), Value::String(turn.created_at.clone()));
            rec.insert("content".into(), Value::String(turn.content.clone()));
            if let Some(ref model) = turn.model {
                rec.insert("model".into(), Value::String(model.clone()));
            }
            if let Some(ref thinking) = turn.thinking {
                rec.insert("thinking".into(), Value::String(thinking.clone()));
            }
            if !turn.tool_calls.is_empty() {
                let calls: Vec<Value> = turn
                    .tool_calls
                    .iter()
                    .map(|tc| {
                        let mut obj = Map::new();
                        if let Some(ref id) = tc.id {
                            obj.insert("id".into(), Value::String(id.clone()));
                        }
                        obj.insert("name".into(), Value::String(tc.name.clone()));
                        let args_val = match &tc.arguments {
                            Some(Value::Object(m)) => Value::Object(m.clone()),
                            Some(other) => serde_json::json!({ "value": other }),
                            None => serde_json::json!({}),
                        };
                        obj.insert("args".into(), args_val);
                        Value::Object(obj)
                    })
                    .collect();
                rec.insert("tool_calls".into(), Value::Array(calls));
            }
            if let Some(ref usage) = turn.usage {
                if let Some(i) = usage.input_tokens {
                    rec.insert("input_tokens".into(), Value::from(i));
                }
                if let Some(o) = usage.output_tokens {
                    rec.insert("output_tokens".into(), Value::from(o));
                }
                if let Some(c) = usage.cache_read_tokens {
                    rec.insert("cache_read_tokens".into(), Value::from(c));
                }
            }
            if let Ok(line) = serde_json::to_string(&Value::Object(rec)) {
                lines.push(line);
            }
            step_index += 1;
            continue;
        }

        if turn.turn_type == TurnType::Checkpoint {
            let rec = serde_json::json!({
                "step_index": step_index,
                "source": "SYSTEM",
                "type": "CHECKPOINT",
                "status": "DONE",
                "created_at": turn.created_at,
                "content": turn.content,
            });
            if let Ok(line) = serde_json::to_string(&rec) {
                lines.push(line);
            }
            step_index += 1;
        }
    }

    format!("{}\n", lines.join("\n"))
}
