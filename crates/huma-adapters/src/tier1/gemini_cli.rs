//! Tier 1 Adapter #5: `gemini-cli` (Google Gemini CLI).
//!
//! Features:
//! - Honors `GEMINI_CLI_HOME` env override (`<GEMINI_CLI_HOME>/.gemini`); defaults to `~/.gemini`
//! - **CRITICAL FALSE-POSITIVE GUARD**: NEVER treats `~/.gemini`, `~/.gemini/settings.json`,
//!   `~/.gemini/antigravity`, or empty `tmp/<dir>` as Gemini CLI! Only detects when >=1
//!   `tmp/<proj>/chats/session-*.{json,jsonl}` exists OR `find_binary("gemini", env)` succeeds.
//! - Supports both `.json` snapshots and `.jsonl` append logs (including `$set` patch lines,
//!   `.project_root` sibling CWD, `thoughts`, `toolCalls` + `functionResponse` normalization,
//!   `tokens`/`usage`, and resilience to literal `null`, numbers, arrays, and malformed lines)
//! - Native `.json` snapshot restore + `.project_root` writing + collision guard + multi-head
//!   `target_conversation_id` coexistence + handoff mode

use crate::error::{AdapterError, AdapterResult};
use crate::generic::handoff::{create_handoff_restore, materialize_handoff_bundle};
use crate::generic::jsonl_driver::should_skip_by_mtime;
use crate::generic::utils::{
    atomic_write_file, canonicalize_path_str, derive_session_title, extract_text_from_json,
    filter_turns_since_step, find_binary, is_safe_id, normalize_timestamp, normalize_usage,
    now_iso, parse_timestamp_ms, paths_match_project, resolve_path_lexical, safe_stat_mtime_iso,
    safe_stat_mtime_ms, sanitize_safe_id, shell_quote_double, synthesize_markdown_context,
};
use crate::types::{
    AdapterEnv, ExportOptions, ExportedSession, ExportedTurn, HarnessAdapter, HarnessDetection,
    HydratedHeadSnapshot, ListFilter, LiveSessionSummary, RestoreMode, RestoreOptions,
    RestoreResult,
};
use chrono::{DateTime, Datelike, Timelike, Utc};
use huma_core::ids::HarnessId;
use huma_core::model::{ToolCall, TurnRole, TurnStatus, TurnType};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Debug, Clone, Default)]
pub struct GeminiCliAdapter {
    pub gemini_dir_override: Option<PathBuf>,
}

impl GeminiCliAdapter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_dir(gemini_dir: PathBuf) -> Self {
        Self {
            gemini_dir_override: Some(gemini_dir),
        }
    }

    pub fn resolve_dirs(&self, env: &AdapterEnv) -> (PathBuf, PathBuf) {
        let gemini_dir = if let Some(ref custom) = self.gemini_dir_override {
            custom.clone()
        } else if let Some(cli_home) = env.env_var("GEMINI_CLI_HOME") {
            resolve_path_lexical(env, cli_home).join(".gemini")
        } else {
            env.home_dir.join(".gemini")
        };
        let tmp_dir = gemini_dir.join("tmp");
        (gemini_dir, tmp_dir)
    }

    pub fn find_all_session_files(&self, env: &AdapterEnv) -> Vec<PathBuf> {
        let (gemini_dir, tmp_dir) = self.resolve_dirs(env);
        if env.is_tcc_protected(&gemini_dir)
            || env.is_tcc_protected(&tmp_dir)
            || !tmp_dir.is_dir()
        {
            return Vec::new();
        }
        let mut files = Vec::new();
        let Ok(proj_entries) = fs::read_dir(&tmp_dir) else {
            return files;
        };
        for proj_entry in proj_entries.flatten() {
            let Ok(ft) = proj_entry.file_type() else {
                continue;
            };
            if !ft.is_dir() {
                continue;
            }
            let chats_dir = proj_entry.path().join("chats");
            let Ok(chat_entries) = fs::read_dir(&chats_dir) else {
                continue;
            };
            for chat_entry in chat_entries.flatten() {
                let Ok(cft) = chat_entry.file_type() else {
                    continue;
                };
                if !cft.is_file() {
                    continue;
                }
                let name = chat_entry.file_name().to_string_lossy().into_owned();
                if is_gemini_session_filename(&name) {
                    files.push(chat_entry.path());
                }
            }
        }
        files.sort();
        files
    }
}

fn is_gemini_session_filename(name: &str) -> bool {
    name.starts_with("session-") && (name.ends_with(".json") || name.ends_with(".jsonl"))
}

fn resolve_project_root_near_chat_file(file_path: &Path) -> Option<String> {
    // Expected layout: <geminiDir>/tmp/<project>/chats/session-*.{json,jsonl}
    let chats_dir = file_path.parent()?;
    let proj_tmp_dir = chats_dir.parent()?;
    let project_root_file = proj_tmp_dir.join(".project_root");
    let content = fs::read_to_string(project_root_file).ok()?;
    let trimmed = content.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn extract_gemini_thoughts(raw: &Map<String, Value>) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(thinking) = raw.get("thinking").and_then(Value::as_str) {
        if !thinking.trim().is_empty() {
            parts.push(thinking.trim().to_string());
        }
    }
    match raw.get("thoughts") {
        Some(Value::String(s)) => {
            if !s.trim().is_empty() {
                parts.push(s.trim().to_string());
            }
        }
        Some(Value::Array(items)) => {
            for item in items {
                match item {
                    Value::String(s) if !s.trim().is_empty() => parts.push(s.trim().to_string()),
                    Value::Object(obj) => {
                        let subject = obj
                            .get("subject")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .unwrap_or("");
                        let desc = obj
                            .get("description")
                            .and_then(Value::as_str)
                            .or_else(|| obj.get("text").and_then(Value::as_str))
                            .map(str::trim)
                            .unwrap_or("");
                        let combined = match (subject.is_empty(), desc.is_empty()) {
                            (false, false) => format!("{subject}: {desc}"),
                            (true, false) => desc.to_string(),
                            (false, true) => subject.to_string(),
                            (true, true) => String::new(),
                        };
                        if !combined.is_empty() {
                            parts.push(combined);
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n\n"))
    }
}

fn normalize_gemini_tool_result(val: Option<&Value>) -> Option<Value> {
    let v = val?;
    if v.is_null() {
        return None;
    }
    if v.is_string() {
        return Some(v.clone());
    }
    if let Some(arr) = v.as_array() {
        let extracted: Vec<String> = arr
            .iter()
            .filter_map(|item| {
                if let Some(s) = item.as_str() {
                    return (!s.is_empty()).then(|| s.to_string());
                }
                let obj = item.as_object()?;
                if let Some(resp) = obj
                    .get("functionResponse")
                    .and_then(|fr| fr.get("response"))
                    .and_then(Value::as_object)
                {
                    if let Some(out) = resp.get("output").and_then(Value::as_str) {
                        return Some(out.to_string());
                    }
                    if let Some(err) = resp.get("error").and_then(Value::as_str) {
                        return Some(err.to_string());
                    }
                    return serde_json::to_string(resp).ok();
                }
                obj.get("text")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
            })
            .collect();
        if !extracted.is_empty() {
            return Some(Value::String(extracted.join("\n")));
        }
    }
    Some(v.clone())
}

fn map_gemini_role(raw_type: Option<&str>, raw_role: Option<&str>) -> Option<TurnRole> {
    let candidate = raw_role.or(raw_type)?.trim().to_ascii_lowercase();
    match candidate.as_str() {
        "user" | "human" => Some(TurnRole::User),
        "gemini" | "assistant" | "model" => Some(TurnRole::Assistant),
        "tool" | "tool_result" => Some(TurnRole::Tool),
        "system" | "info" | "error" => Some(TurnRole::System),
        _ => None,
    }
}

fn map_gemini_status(raw: &Map<String, Value>) -> TurnStatus {
    let lower = raw
        .get("status")
        .or_else(|| raw.get("type"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    let has_err = raw
        .get("error")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    if lower == "error" || lower == "failed" || has_err {
        return TurnStatus::Error;
    }
    if lower == "cancelled" || lower == "canceled" || lower == "aborted" {
        return TurnStatus::Cancelled;
    }
    TurnStatus::Completed
}

#[derive(Debug, Clone)]
pub struct ParsedGeminiSession {
    pub session_id: String,
    pub file_path: PathBuf,
    pub cwd: Option<String>,
    pub title: String,
    pub turns: Vec<ExportedTurn>,
    pub models_used: Vec<String>,
    pub first_timestamp: Option<String>,
    pub last_timestamp: Option<String>,
}

pub fn parse_gemini_cli_session_file(
    file_path: &Path,
    opts: &ExportOptions,
) -> AdapterResult<ParsedGeminiSession> {
    let is_jsonl = file_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("jsonl"));
    let base_name = file_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let raw_text = fs::read_to_string(file_path)?;

    let mut session_id = base_name
        .strip_prefix("session-")
        .unwrap_or(&base_name)
        .to_string();
    let mut cwd = resolve_project_root_near_chat_file(file_path);
    let mut explicit_title: Option<String> = None;
    let mut meta_start: Option<String> = None;
    let mut meta_end: Option<String> = None;
    let mut raw_messages: Vec<Map<String, Value>> = Vec::new();

    if !is_jsonl {
        if let Ok(Value::Object(snap)) = serde_json::from_str::<Value>(raw_text.trim()) {
            if let Some(sid) = snap
                .get("sessionId")
                .or_else(|| snap.get("id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                session_id = sid.to_string();
            }
            if let Some(c) = snap
                .get("cwd")
                .or_else(|| snap.get("projectRoot"))
                .or_else(|| snap.get("workspacePath"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                cwd = Some(c.to_string());
            }
            if let Some(t) = snap
                .get("summary")
                .or_else(|| snap.get("title"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                explicit_title = Some(t.to_string());
            }
            meta_start = snap.get("startTime").and_then(normalize_timestamp);
            meta_end = snap.get("lastUpdated").and_then(normalize_timestamp);
            if let Some(Value::Array(msgs)) = snap.get("messages") {
                for m in msgs {
                    if let Some(obj) = m.as_object() {
                        raw_messages.push(obj.clone());
                    }
                }
            }
        }
    } else {
        for line in raw_text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(Value::Object(rec)) = serde_json::from_str::<Value>(trimmed) else {
                // Safely ignore literal `null`, primitives (`42`), arrays (`[]`), and malformed lines
                continue;
            };

            if let Some(sid) = rec
                .get("sessionId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                session_id = sid.to_string();
            }
            if cwd.is_none() {
                if let Some(c) = rec
                    .get("cwd")
                    .or_else(|| rec.get("projectRoot"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    cwd = Some(c.to_string());
                }
            }
            if let Some(t) = rec
                .get("summary")
                .or_else(|| rec.get("title"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                explicit_title = Some(t.to_string());
            }

            if let Some(Value::Object(patch)) = rec.get("$set") {
                if let Some(s) = patch
                    .get("summary")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    explicit_title = Some(s.to_string());
                }
                if let Some(t) = patch
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    explicit_title = Some(t.to_string());
                }
                if let Some(ts) = patch.get("lastUpdated").and_then(normalize_timestamp) {
                    meta_end = Some(ts);
                }
                continue;
            }

            if meta_start.is_none() {
                meta_start = rec.get("startTime").and_then(normalize_timestamp);
            }
            if let Some(upd) = rec.get("lastUpdated").and_then(normalize_timestamp) {
                meta_end = Some(upd);
            }

            if matches!(
                rec.get("type").and_then(Value::as_str),
                Some("session" | "metadata" | "header")
            ) {
                continue;
            }

            if let Some(Value::Object(inner)) = rec.get("message") {
                raw_messages.push(inner.clone());
            } else {
                raw_messages.push(rec);
            }
        }
    }

    // Parse messages into ExportedTurns
    let mut turns = Vec::new();
    let mut models_set: BTreeSet<String> = BTreeSet::new();
    let mut first_user_text: Option<String> = None;
    let mut first_timestamp: Option<String> = None;
    let mut last_timestamp: Option<String> = None;
    let mut seq: u64 = 0;

    for msg in &raw_messages {
        let Some(role) = map_gemini_role(
            msg.get("type").and_then(Value::as_str),
            msg.get("role").and_then(Value::as_str),
        ) else {
            continue;
        };
        if role == TurnRole::System && !opts.include_system_messages {
            continue;
        }
        if role == TurnRole::Tool && !opts.include_tool_results {
            continue;
        }

        let ts = msg.get("timestamp").and_then(normalize_timestamp);
        if let Some(ref t) = ts {
            if first_timestamp.is_none() {
                first_timestamp = Some(t.clone());
            }
            last_timestamp = Some(t.clone());
        }

        let content = match msg.get("content") {
            Some(Value::String(s)) => s.trim().to_string(),
            Some(other) => extract_text_from_json(other).trim().to_string(),
            None => msg
                .get("text")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("")
                .to_string(),
        };
        let thinking = extract_gemini_thoughts(msg);

        let raw_calls = msg
            .get("toolCalls")
            .or_else(|| msg.get("tool_calls"))
            .and_then(Value::as_array);
        let mut tool_calls = Vec::new();
        if let Some(calls) = raw_calls {
            for item in calls {
                let Some(tc) = item.as_object() else {
                    continue;
                };
                let Some(name) = tc
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let err_text = tc
                    .get("error")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .or_else(|| {
                        if tc.get("status").and_then(Value::as_str) == Some("error") {
                            tc.get("result")
                                .and_then(Value::as_str)
                                .map(ToString::to_string)
                        } else {
                            None
                        }
                    });
                tool_calls.push(ToolCall {
                    id: tc.get("id").and_then(Value::as_str).map(ToString::to_string),
                    name: name.to_string(),
                    arguments: tc
                        .get("args")
                        .or_else(|| tc.get("arguments"))
                        .or_else(|| tc.get("input"))
                        .cloned(),
                    output: normalize_gemini_tool_result(
                        tc.get("result").or_else(|| tc.get("output")),
                    ),
                    error: err_text,
                });
            }
        }

        if content.is_empty() && thinking.is_none() && tool_calls.is_empty() {
            continue;
        }

        if role == TurnRole::User && first_user_text.is_none() && !content.is_empty() {
            first_user_text = Some(content.clone());
        }

        let model = if role == TurnRole::Assistant {
            msg.get("model")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
        } else {
            None
        };
        if let Some(ref m) = model {
            models_set.insert(m.clone());
        }

        let usage = if role == TurnRole::Assistant {
            msg.get("tokens")
                .and_then(normalize_usage)
                .or_else(|| msg.get("usage").and_then(normalize_usage))
        } else {
            None
        };

        let is_tool_only = content.is_empty() && !tool_calls.is_empty();
        let turn_type = if role == TurnRole::Tool {
            TurnType::ToolResult
        } else if is_tool_only {
            TurnType::ToolCall
        } else {
            TurnType::Message
        };
        let final_content = if !content.is_empty() {
            content
        } else if !tool_calls.is_empty() {
            let names: Vec<&str> = tool_calls.iter().map(|t| t.name.as_str()).collect();
            format!("[Tool calls: {}]", names.join(", "))
        } else {
            "[Thinking]".to_string()
        };

        seq += 1;
        turns.push(ExportedTurn {
            step_index: Some(seq),
            role,
            turn_type,
            content: final_content,
            thinking,
            tool_calls,
            model,
            status: map_gemini_status(msg),
            usage,
            code_provenance: None,
            created_at: ts.unwrap_or_else(now_iso),
            native_turn_id: msg.get("id").and_then(Value::as_str).map(ToString::to_string),
            native_parent_turn_id: None,
            metadata: None,
        });
    }

    let mtime_iso = safe_stat_mtime_iso(file_path);
    let title = derive_session_title(
        &[explicit_title.as_deref(), first_user_text.as_deref()],
        "Gemini CLI",
        &session_id,
    );

    Ok(ParsedGeminiSession {
        session_id,
        file_path: file_path.to_path_buf(),
        cwd,
        title,
        turns,
        models_used: models_set.into_iter().collect(),
        first_timestamp: meta_start.or(first_timestamp).or_else(|| Some(mtime_iso.clone())),
        last_timestamp: meta_end.or(last_timestamp).or(Some(mtime_iso)),
    })
}

fn compute_gemini_project_hash(env: &AdapterEnv, target_cwd: &str) -> String {
    let canon = canonicalize_path_str(env, target_cwd);
    let digest = Sha256::digest(canon.as_bytes());
    hex::encode(digest)
}

fn write_gemini_native_snapshot(
    target_file: &Path,
    session_id: &str,
    project_hash: &str,
    target_cwd: &str,
    snapshot: &HydratedHeadSnapshot,
) -> AdapterResult<()> {
    let mut messages = Vec::new();
    for (idx, turn) in snapshot.turns.iter().enumerate() {
        let msg_type = match turn.role {
            TurnRole::User => "user",
            TurnRole::Assistant => "gemini",
            TurnRole::Tool => "tool",
            TurnRole::System => "info",
        };
        let mut obj = Map::new();
        obj.insert("id".into(), Value::String(format!("msg-{idx}")));
        obj.insert("timestamp".into(), Value::String(turn.created_at.clone()));
        obj.insert("type".into(), Value::String(msg_type.into()));
        obj.insert("content".into(), Value::String(turn.content.clone()));
        if let Some(ref thinking) = turn.thinking {
            obj.insert(
                "thoughts".into(),
                Value::Array(vec![serde_json::json!({ "description": thinking })]),
            );
        }
        if let Some(ref model) = turn.model {
            obj.insert("model".into(), Value::String(model.clone()));
        }
        if !turn.tool_calls.is_empty() {
            let calls: Vec<Value> = turn
                .tool_calls
                .iter()
                .map(|tc| {
                    let mut c = Map::new();
                    if let Some(ref id) = tc.id {
                        c.insert("id".into(), Value::String(id.clone()));
                    }
                    c.insert("name".into(), Value::String(tc.name.clone()));
                    if let Some(ref args) = tc.arguments {
                        c.insert("args".into(), args.clone());
                    }
                    if let Some(ref out) = tc.output {
                        c.insert("result".into(), out.clone());
                    }
                    if let Some(ref err) = tc.error {
                        c.insert("error".into(), Value::String(err.clone()));
                        c.insert("status".into(), Value::String("error".into()));
                    }
                    Value::Object(c)
                })
                .collect();
            obj.insert("toolCalls".into(), Value::Array(calls));
        }
        if let Some(ref usage) = turn.usage {
            let mut u = Map::new();
            if let Some(i) = usage.input_tokens {
                u.insert("input".into(), Value::from(i));
            }
            if let Some(o) = usage.output_tokens {
                u.insert("output".into(), Value::from(o));
            }
            if let Some(c) = usage.cache_read_tokens {
                u.insert("cached".into(), Value::from(c));
            }
            if let Some(t) = usage.total_tokens {
                u.insert("total".into(), Value::from(t));
            }
            if !u.is_empty() {
                obj.insert("tokens".into(), Value::Object(u));
            }
        }
        messages.push(Value::Object(obj));
    }

    let payload = serde_json::json!({
        "sessionId": session_id,
        "projectHash": project_hash,
        "projectRoot": target_cwd,
        "startTime": snapshot.session.created_at,
        "lastUpdated": snapshot.snapshot.created_at,
        "summary": snapshot.session.title,
        "messages": messages,
    });
    let json = serde_json::to_string_pretty(&payload)?;
    atomic_write_file(target_file, format!("{json}\n").as_bytes())
}

#[async_trait::async_trait]
impl HarnessAdapter for GeminiCliAdapter {
    fn id(&self) -> HarnessId {
        HarnessId::GeminiCli
    }

    fn display_name(&self) -> &'static str {
        "Gemini CLI"
    }

    async fn detect(&self, env: &AdapterEnv) -> AdapterResult<HarnessDetection> {
        let (gemini_dir, tmp_dir) = self.resolve_dirs(env);

        // Strict non-false-positive rule: only return true when actual session-*.{json,jsonl}
        // files exist OR the `gemini` binary is present on PATH (never on bare `~/.gemini` or
        // `~/.gemini/antigravity` or `~/.gemini/settings.json`!).
        let session_files = self.find_all_session_files(env);
        if !session_files.is_empty() {
            return Ok(HarnessDetection {
                harness: self.id(),
                display_name: self.display_name().to_string(),
                detected: true,
                data_dir: Some(tmp_dir),
                details: None,
            });
        }

        if let Some(bin_path) = find_binary("gemini", env) {
            let data_dir = if !env.is_tcc_protected(&tmp_dir) && tmp_dir.exists() {
                tmp_dir
            } else if !env.is_tcc_protected(&gemini_dir) && gemini_dir.exists() {
                gemini_dir
            } else {
                bin_path
            };
            return Ok(HarnessDetection {
                harness: self.id(),
                display_name: self.display_name().to_string(),
                detected: true,
                data_dir: Some(data_dir),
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
            let Ok(parsed) = parse_gemini_cli_session_file(&file_path, &default_opts) else {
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
        let (gemini_dir, tmp_dir) = self.resolve_dirs(&env);
        if env.is_tcc_protected(&gemini_dir) {
            return Err(AdapterError::TccProtectedPath {
                path: gemini_dir.display().to_string(),
            });
        }
        if env.is_tcc_protected(&tmp_dir) {
            return Err(AdapterError::TccProtectedPath {
                path: tmp_dir.display().to_string(),
            });
        }
        let mut matched: Option<ParsedGeminiSession> = None;

        for file_path in self.find_all_session_files(&env) {
            let Ok(parsed) = parse_gemini_cli_session_file(&file_path, opts) else {
                continue;
            };
            let base_no_ext = file_path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            if parsed.session_id == conversation_id
                || base_no_ext == conversation_id
                || base_no_ext == format!("session-{conversation_id}")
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
            tags: vec!["gemini-cli".to_string()],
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
        let (gemini_dir, tmp_dir) = self.resolve_dirs(&env);

        if opts.mode == RestoreMode::Handoff || opts.dry_run {
            return create_handoff_restore(
                self.id(),
                self.display_name(),
                snapshot,
                opts,
                Some(|handoff_path: &Path, target_cwd: &Path| {
                    format!(
                        "cd {} && gemini -i \"Read {} and continue the restored session.\"",
                        shell_quote_double(&target_cwd.to_string_lossy()),
                        handoff_path.display()
                    )
                }),
                None,
            );
        }

        if env.is_tcc_protected(&gemini_dir) {
            return Err(AdapterError::TccProtectedPath {
                path: gemini_dir.display().to_string(),
            });
        }
        if env.is_tcc_protected(&tmp_dir) {
            return Err(AdapterError::TccProtectedPath {
                path: tmp_dir.display().to_string(),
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
            if snapshot.head.harness == HarnessId::GeminiCli {
                if let Some(cid) = candidate.filter(|c| is_safe_id(c)) {
                    cid.to_string()
                } else {
                    Uuid::new_v4().to_string()
                }
            } else {
                Uuid::new_v4().to_string()
            }
        };

        // Collision guard across existing Gemini CLI chat files
        let existing_file = self.find_all_session_files(&env).into_iter().find(|f| {
            let stem = f
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            if stem == format!("session-{session_id}") || stem.ends_with(&format!("-{session_id}"))
            {
                return true;
            }
            parse_gemini_cli_session_file(f, &ExportOptions::default())
                .map(|p| p.session_id == session_id)
                .unwrap_or(false)
        });

        if let Some(ref existing) = existing_file {
            if !opts.force {
                return Err(AdapterError::RestoreFailed {
                    harness: self.id(),
                    message: format!(
                        "Gemini CLI session file already exists for session \"{session_id}\" at \"{}\". Pass force to overwrite it.",
                        existing.display()
                    ),
                });
            }
        }

        let project_hash = compute_gemini_project_hash(&env, &target_cwd_str);
        let proj_tmp_dir = tmp_dir.join(&project_hash);
        let chats_dir = proj_tmp_dir.join("chats");

        // Write `.project_root` sibling so Gemini CLI & Huma resolve CWD cleanly
        atomic_write_file(&proj_tmp_dir.join(".project_root"), target_cwd_str.as_bytes())?;

        let stamp_dt: DateTime<Utc> = snapshot
            .snapshot
            .created_at
            .parse::<DateTime<Utc>>()
            .unwrap_or_else(|_| Utc::now());
        let stamp_prefix = format!(
            "{:04}-{:02}-{:02}T{:02}-{:02}",
            stamp_dt.year(),
            stamp_dt.month(),
            stamp_dt.day(),
            stamp_dt.hour(),
            stamp_dt.minute()
        );

        let target_file = existing_file
            .unwrap_or_else(|| chats_dir.join(format!("session-{stamp_prefix}-{session_id}.json")));

        write_gemini_native_snapshot(
            &target_file,
            &session_id,
            &project_hash,
            &target_cwd_str,
            snapshot,
        )?;

        let launch_command = format!(
            "cd {} && gemini --resume {session_id}",
            shell_quote_double(&target_cwd_str)
        );
        let instructions = format!(
            "Wrote native Gemini CLI session ({} turn(s)) to: {}\nResume with: {launch_command}",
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
