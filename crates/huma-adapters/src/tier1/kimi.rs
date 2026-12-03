//! Tier 1 Adapter #10: `kimi` (Kimi CLI).
//!
//! Features:
//! - Honors `KIMI_SHARE_DIR` / `KIMI_HOME` / `KIMI_CODE_HOME` env overrides; defaults to `~/.kimi`
//!   with `~/.kimi-code` fallback (scanning both when both exist)
//! - MD5 workdir key mapping via `generic::utils::md5_hex` and `<kimiDir>/kimi.json` (`work_dirs`)
//! - `state.json` / legacy `metadata.json` title extraction (`custom_title`, ignoring `"Untitled"`)
//! - `context.jsonl` parsing (`_system_prompt`, `_checkpoint`, synthetic `<system>CHECKPOINT N</system>`
//!   filter, `_usage` retroactive token attachment, `think` + `tool_calls` + paired `role:"tool"` output)
//! - `wire.jsonl` (`agents/main/wire.jsonl` fallback) timestamps, `modelsUsed`, token usage, and full
//!   fallback turn synthesis when `context.jsonl` is absent or metadata-only
//! - Native 4-file atomic restore (`context.jsonl` with paired `role:"tool"` lines, `wire.jsonl`,
//!   `state.json`, and `kimi.json` upsert preserving extra keys) with strict `sanitize_safe_id`
//!   shell-metacharacter guard, collision guard, multi-head `target_conversation_id` coexistence,
//!   and portable `RestoreMode::Handoff`

use crate::error::{AdapterError, AdapterResult};
use crate::generic::handoff::{create_handoff_restore, materialize_handoff_bundle};
use crate::generic::utils::{
    atomic_write_file, canonicalize_path_str, derive_session_title, filter_turns_since_step,
    is_safe_id, md5_hex, normalize_timestamp_num, now_iso, parse_timestamp_ms,
    paths_match_project, resolve_path_lexical, safe_stat_mtime_iso, safe_stat_mtime_ms,
    sanitize_safe_id, shell_quote_double, synthesize_markdown_context,
};
use crate::types::{
    AdapterEnv, ExportOptions, ExportedSession, ExportedTurn, HarnessAdapter, HarnessDetection,
    HydratedHeadSnapshot, ListFilter, LiveSessionSummary, RestoreMode, RestoreOptions,
    RestoreResult,
};
use huma_core::ids::HarnessId;
use huma_core::model::{TokenUsage, ToolCall, TurnRole, TurnStatus, TurnType};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use uuid::Uuid;

#[derive(Debug, Clone, Default)]
pub struct KimiAdapter {
    pub kimi_dir_override: Option<PathBuf>,
}

impl KimiAdapter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_dir(kimi_dir: PathBuf) -> Self {
        Self {
            kimi_dir_override: Some(kimi_dir),
        }
    }

    /// Returns `(primary_kimi_dir, optional_fallback_kimi_code_dir)`.
    pub fn resolve_dirs(&self, env: &AdapterEnv) -> (PathBuf, Option<PathBuf>) {
        if let Some(ref custom) = self.kimi_dir_override {
            return (custom.clone(), None);
        }
        if let Some(env_dir) = env
            .env_var("KIMI_SHARE_DIR")
            .or_else(|| env.env_var("KIMI_HOME"))
            .or_else(|| env.env_var("KIMI_CODE_HOME"))
        {
            return (resolve_path_lexical(env, env_dir), None);
        }

        let dot_kimi = env.home_dir.join(".kimi");
        let dot_kimi_code = env.home_dir.join(".kimi-code");
        let has_dot_kimi = !env.is_tcc_protected(&dot_kimi) && dot_kimi.exists();
        let has_dot_kimi_code = !env.is_tcc_protected(&dot_kimi_code) && dot_kimi_code.exists();

        if has_dot_kimi {
            (dot_kimi, has_dot_kimi_code.then_some(dot_kimi_code))
        } else if has_dot_kimi_code {
            (dot_kimi_code, None)
        } else {
            (dot_kimi, Some(dot_kimi_code))
        }
    }

    fn candidate_roots(&self, env: &AdapterEnv) -> Vec<PathBuf> {
        let (primary, fallback) = self.resolve_dirs(env);
        let mut roots = vec![primary.clone()];
        if let Some(fb) = fallback {
            if fb != primary {
                roots.push(fb);
            }
        }
        roots
    }

    fn collect_all_session_dirs(
        &self,
        env: &AdapterEnv,
        project_hint: Option<&str>,
    ) -> Vec<DiscoveredKimiSessionDir> {
        let mut hint_hashes: HashSet<String> = HashSet::new();
        let mut canonical_hint: Option<String> = None;
        if let Some(hint) = project_hint {
            let canon = canonicalize_path_str(env, hint);
            hint_hashes.insert(encode_kimi_work_dir_hash(env, &canon, "local"));
            let lexical = resolve_path_lexical(env, hint).to_string_lossy().into_owned();
            hint_hashes.insert(md5_hex(lexical.as_bytes()));
            hint_hashes.insert(md5_hex(hint.as_bytes()));
            canonical_hint = Some(canon);
        }

        let mut found = Vec::new();
        for root in self.candidate_roots(env) {
            let sessions_root = root.join("sessions");
            if env.is_tcc_protected(&sessions_root) || !sessions_root.is_dir() {
                continue;
            }
            let work_dir_map = load_kimi_work_dir_map(env, &root);

            let Ok(wd_entries) = fs::read_dir(&sessions_root) else {
                continue;
            };
            for wd_entry in wd_entries.flatten() {
                let Ok(ft) = wd_entry.file_type() else {
                    continue;
                };
                if !ft.is_dir() {
                    continue;
                }
                let work_dir_key = wd_entry.file_name().to_string_lossy().into_owned();
                if work_dir_key.starts_with('.') {
                    continue;
                }
                let wd_group_path = wd_entry.path();
                let mapped_work_dir = work_dir_map.get(&work_dir_key).cloned().or_else(|| {
                    if hint_hashes.contains(&work_dir_key) {
                        canonical_hint.clone()
                    } else {
                        None
                    }
                });

                let Ok(sess_entries) = fs::read_dir(&wd_group_path) else {
                    continue;
                };
                for sess_entry in sess_entries.flatten() {
                    let Ok(sft) = sess_entry.file_type() else {
                        continue;
                    };
                    if !sft.is_dir() {
                        continue;
                    }
                    let sess_name = sess_entry.file_name().to_string_lossy().into_owned();
                    if sess_name.starts_with('.') {
                        continue;
                    }
                    let session_dir = sess_entry.path();
                    let has_context = session_dir.join("context.jsonl").is_file();
                    let has_wire = find_session_wire_file(&session_dir).is_some();
                    if has_context || has_wire {
                        found.push(DiscoveredKimiSessionDir {
                            session_id: sess_name,
                            session_dir,
                            work_dir_key: work_dir_key.clone(),
                            resolved_work_dir: mapped_work_dir.clone(),
                        });
                    }
                }
            }
        }
        found
    }
}

struct DiscoveredKimiSessionDir {
    session_id: String,
    session_dir: PathBuf,
    work_dir_key: String,
    resolved_work_dir: Option<String>,
}

/// Computes Moonshot Kimi CLI's `sessions/<workdir-hash>/` directory key:
/// lowercase RFC 1321 MD5 hex of the TCC-safe canonical working directory path
/// (prefixed with `<kaos>_` when `kaos != "local"`).
pub fn encode_kimi_work_dir_hash(env: &AdapterEnv, work_dir_path: &str, kaos: &str) -> String {
    let canonical = canonicalize_path_str(env, work_dir_path);
    let hash = md5_hex(canonical.as_bytes());
    if kaos == "local" || kaos.trim().is_empty() {
        hash
    } else {
        format!("{}_{hash}", kaos.trim())
    }
}

/// Strict Kimi session ID validator rejecting path traversal and shell metacharacters.
pub fn sanitize_kimi_session_id(raw_id: &str) -> AdapterResult<String> {
    sanitize_safe_id(raw_id).map_err(|_| AdapterError::RestoreFailed {
        harness: HarnessId::Kimi,
        message: format!("Invalid Kimi session ID: \"{raw_id}\""),
    })
}

fn synthetic_checkpoint_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)^<system>\s*CHECKPOINT\s+\d+\s*</system>$")
            .expect("valid synthetic checkpoint regex")
    })
}

fn is_synthetic_checkpoint_user_prompt(text: &str) -> bool {
    synthetic_checkpoint_regex().is_match(text.trim())
}

fn unix_seconds_to_iso(val: &Value) -> Option<String> {
    let raw = val.as_f64()?;
    if !raw.is_finite() || raw <= 0.0 {
        return None;
    }
    normalize_timestamp_num(raw)
}

fn iso_to_unix_seconds(iso: &str) -> f64 {
    parse_timestamp_ms(iso)
        .map(|ms| (ms as f64) / 1000.0)
        .unwrap_or_else(|| (chrono::Utc::now().timestamp_millis() as f64) / 1000.0)
}

fn extract_kimi_parts(content: Option<&Value>) -> (String, Option<String>) {
    match content {
        Some(Value::String(s)) => (s.trim().to_string(), None),
        Some(Value::Array(items)) => {
            let mut text_parts: Vec<String> = Vec::new();
            let mut think_parts: Vec<String> = Vec::new();
            for item in items {
                let Some(obj) = item.as_object() else {
                    continue;
                };
                let p_type = obj.get("type").and_then(Value::as_str);
                match p_type {
                    Some("text") | None => {
                        if let Some(t) = obj
                            .get("text")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            text_parts.push(t.to_string());
                        }
                    }
                    Some("think") => {
                        if let Some(t) = obj
                            .get("think")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            think_parts.push(t.to_string());
                        }
                    }
                    _ => {}
                }
            }
            let text = text_parts.join("\n\n").trim().to_string();
            let thinking = if think_parts.is_empty() {
                None
            } else {
                Some(think_parts.join("\n\n"))
            };
            (text, thinking)
        }
        _ => (String::new(), None),
    }
}

fn parse_tool_call_args(raw: Option<&Value>) -> Option<Value> {
    let v = raw?;
    if let Some(s) = v.as_str() {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Some(json!({}));
        }
        return Some(serde_json::from_str::<Value>(trimmed).unwrap_or_else(|_| v.clone()));
    }
    Some(v.clone())
}

fn load_kimi_work_dir_map(env: &AdapterEnv, kimi_dir: &Path) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let meta_path = kimi_dir.join("kimi.json");
    if env.is_tcc_protected(&meta_path) || !meta_path.is_file() {
        return map;
    }
    let Ok(raw) = fs::read_to_string(&meta_path) else {
        return map;
    };
    let Ok(Value::Object(parsed)) = serde_json::from_str::<Value>(&raw) else {
        return map;
    };
    let Some(work_dirs) = parsed.get("work_dirs").and_then(Value::as_array) else {
        return map;
    };
    for item in work_dirs {
        let Some(wd) = item.as_object() else {
            continue;
        };
        let Some(raw_path) = wd
            .get("path")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let kaos = wd
            .get("kaos")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("local");
        let raw_hash = md5_hex(raw_path.as_bytes());
        let canon_hash = encode_kimi_work_dir_hash(env, raw_path, "local");
        map.insert(raw_hash.clone(), raw_path.to_string());
        map.insert(canon_hash.clone(), raw_path.to_string());
        if kaos != "local" {
            map.insert(format!("{kaos}_{raw_hash}"), raw_path.to_string());
            map.insert(format!("{kaos}_{canon_hash}"), raw_path.to_string());
        }
    }
    map
}

fn upsert_kimi_work_dir_meta(
    env: &AdapterEnv,
    kimi_dir: &Path,
    work_dir_path: &str,
    session_id: &str,
) -> AdapterResult<()> {
    let meta_path = kimi_dir.join("kimi.json");
    let mut work_dirs: Vec<Map<String, Value>> = Vec::new();
    let mut extra_fields: Map<String, Value> = Map::new();

    if meta_path.is_file() {
        if let Ok(raw) = fs::read_to_string(&meta_path) {
            if let Ok(Value::Object(mut parsed)) = serde_json::from_str::<Value>(&raw) {
                if let Some(Value::Array(arr)) = parsed.remove("work_dirs") {
                    for item in arr {
                        if let Value::Object(m) = item {
                            if m.get("path").and_then(Value::as_str).is_some() {
                                work_dirs.push(m);
                            }
                        }
                    }
                }
                extra_fields = parsed;
            }
        }
    }

    let canonical = canonicalize_path_str(env, work_dir_path);
    let mut updated = false;
    for wd in &mut work_dirs {
        let wd_kaos = wd
            .get("kaos")
            .and_then(Value::as_str)
            .unwrap_or("local");
        let wd_path = wd.get("path").and_then(Value::as_str).unwrap_or("");
        if wd_kaos == "local" && canonicalize_path_str(env, wd_path) == canonical {
            wd.insert("path".to_string(), Value::String(canonical.clone()));
            wd.insert("kaos".to_string(), Value::String("local".to_string()));
            wd.insert(
                "last_session_id".to_string(),
                Value::String(session_id.to_string()),
            );
            updated = true;
            break;
        }
    }

    if !updated {
        let mut entry = Map::new();
        entry.insert("path".to_string(), Value::String(canonical));
        entry.insert("kaos".to_string(), Value::String("local".to_string()));
        entry.insert(
            "last_session_id".to_string(),
            Value::String(session_id.to_string()),
        );
        work_dirs.push(entry);
    }

    extra_fields.insert(
        "work_dirs".to_string(),
        Value::Array(work_dirs.into_iter().map(Value::Object).collect()),
    );
    let pretty = format!("{}\n", serde_json::to_string_pretty(&Value::Object(extra_fields))?);
    atomic_write_file(&meta_path, pretty.as_bytes())
}

struct KimiSessionState {
    title: Option<String>,
    archived: bool,
    wire_mtime_iso: Option<String>,
    work_dir: Option<String>,
}

fn read_kimi_session_state(session_dir: &Path) -> KimiSessionState {
    let mut title: Option<String> = None;
    let mut archived = false;
    let mut wire_mtime_iso: Option<String> = None;
    let mut work_dir: Option<String> = None;

    let state_path = session_dir.join("state.json");
    if state_path.is_file() {
        if let Ok(raw) = fs::read_to_string(&state_path) {
            if let Ok(Value::Object(state)) = serde_json::from_str::<Value>(&raw) {
                if let Some(ct) = state
                    .get("custom_title")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    title = Some(ct.to_string());
                } else if let Some(t) = state
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && *s != "Untitled")
                {
                    title = Some(t.to_string());
                }
                if let Some(a) = state.get("archived").and_then(Value::as_bool) {
                    archived = a;
                }
                if let Some(wm) = state.get("wire_mtime") {
                    wire_mtime_iso = unix_seconds_to_iso(wm);
                }
                if let Some(wd) = state
                    .get("work_dir")
                    .or_else(|| state.get("cwd"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    work_dir = Some(wd.to_string());
                }
            }
        }
    }

    let legacy_meta_path = session_dir.join("metadata.json");
    if legacy_meta_path.is_file() && (title.is_none() || work_dir.is_none()) {
        if let Ok(raw) = fs::read_to_string(&legacy_meta_path) {
            if let Ok(Value::Object(legacy)) = serde_json::from_str::<Value>(&raw) {
                if title.is_none() {
                    if let Some(t) = legacy
                        .get("title")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty() && *s != "Untitled")
                    {
                        title = Some(t.to_string());
                    }
                }
                if work_dir.is_none() {
                    if let Some(wd) = legacy
                        .get("work_dir")
                        .or_else(|| legacy.get("cwd"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        work_dir = Some(wd.to_string());
                    }
                }
            }
        }
    }

    KimiSessionState {
        title,
        archived,
        wire_mtime_iso,
        work_dir,
    }
}

fn find_session_wire_file(session_dir: &Path) -> Option<PathBuf> {
    let direct = session_dir.join("wire.jsonl");
    if direct.is_file() {
        return Some(direct);
    }
    let main_agent_wire = session_dir.join("agents").join("main").join("wire.jsonl");
    if main_agent_wire.is_file() {
        return Some(main_agent_wire);
    }
    None
}

#[derive(Default)]
struct ParsedKimiWireInfo {
    turn_timestamps_iso: Vec<String>,
    first_turn_user_text: Option<String>,
    first_timestamp_iso: Option<String>,
    last_timestamp_iso: Option<String>,
    models_used: Vec<String>,
    fallback_turns: Vec<ExportedTurn>,
}

fn parse_kimi_wire_file(wire_path: Option<&Path>) -> ParsedKimiWireInfo {
    let mut info = ParsedKimiWireInfo::default();
    let Some(path) = wire_path.filter(|p| p.is_file()) else {
        return info;
    };
    let Ok(raw_text) = fs::read_to_string(path) else {
        return info;
    };

    let mut models_set: BTreeSet<String> = BTreeSet::new();
    let mut pending_texts: Vec<String> = Vec::new();
    let mut pending_thinks: Vec<String> = Vec::new();
    let mut pending_tool_calls: Vec<ToolCall> = Vec::new();
    // Map tool_call_id -> location: either in pending_tool_calls (None) or flushed turn (Some(turn_idx))
    let mut pending_tool_idx: HashMap<String, usize> = HashMap::new();
    let mut flushed_tool_idx: HashMap<String, (usize, usize)> = HashMap::new();
    let mut pending_model: Option<String> = None;
    let mut pending_usage: Option<TokenUsage> = None;
    let mut pending_assistant_ts: Option<String> = None;

    let flush_fallback_assistant =
        |info: &mut ParsedKimiWireInfo,
         pending_texts: &mut Vec<String>,
         pending_thinks: &mut Vec<String>,
         pending_tool_calls: &mut Vec<ToolCall>,
         pending_tool_idx: &mut HashMap<String, usize>,
         flushed_tool_idx: &mut HashMap<String, (usize, usize)>,
         pending_model: &Option<String>,
         pending_usage: &mut Option<TokenUsage>,
         pending_assistant_ts: &mut Option<String>| {
            let content = pending_texts.concat().trim().to_string();
            let thinking = if pending_thinks.is_empty() {
                None
            } else {
                let s = pending_thinks.concat().trim().to_string();
                if s.is_empty() { None } else { Some(s) }
            };
            if content.is_empty() && thinking.is_none() && pending_tool_calls.is_empty() {
                return;
            }
            let is_tool_only = content.is_empty() && !pending_tool_calls.is_empty();
            let final_content = if !content.is_empty() {
                content
            } else if !pending_tool_calls.is_empty() {
                let names: Vec<&str> = pending_tool_calls.iter().map(|t| t.name.as_str()).collect();
                format!("[Tool calls: {}]", names.join(", "))
            } else {
                "[Thinking]".to_string()
            };
            let turn_idx = info.fallback_turns.len();
            let seq = (turn_idx as u64) + 1;
            for (cid, tc_idx) in pending_tool_idx.drain() {
                flushed_tool_idx.insert(cid, (turn_idx, tc_idx));
            }
            let created_at = pending_assistant_ts
                .take()
                .or_else(|| info.last_timestamp_iso.clone())
                .unwrap_or_else(now_iso);
            info.fallback_turns.push(ExportedTurn {
                step_index: Some(seq),
                role: TurnRole::Assistant,
                turn_type: if is_tool_only {
                    TurnType::ToolCall
                } else {
                    TurnType::Message
                },
                content: final_content,
                thinking,
                tool_calls: std::mem::take(pending_tool_calls),
                model: pending_model.clone(),
                status: TurnStatus::Completed,
                usage: pending_usage.take(),
                code_provenance: None,
                created_at,
                native_turn_id: None,
                native_parent_turn_id: None,
                metadata: None,
            });
            pending_texts.clear();
            pending_thinks.clear();
        };

    for line in raw_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(Value::Object(record)) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if record.get("type").and_then(Value::as_str) == Some("metadata") {
            continue;
        }

        let ts_iso = record.get("timestamp").and_then(unix_seconds_to_iso);
        if let Some(ref t) = ts_iso {
            if info.first_timestamp_iso.is_none() {
                info.first_timestamp_iso = Some(t.clone());
            }
            info.last_timestamp_iso = Some(t.clone());
        }

        let Some(msg) = record.get("message").and_then(Value::as_object) else {
            continue;
        };
        let Some(msg_type) = msg.get("type").and_then(Value::as_str) else {
            continue;
        };
        let empty_payload = Map::new();
        let payload = msg
            .get("payload")
            .and_then(Value::as_object)
            .unwrap_or(&empty_payload);

        match msg_type {
            "TurnBegin" | "SteerInput" => {
                flush_fallback_assistant(
                    &mut info,
                    &mut pending_texts,
                    &mut pending_thinks,
                    &mut pending_tool_calls,
                    &mut pending_tool_idx,
                    &mut flushed_tool_idx,
                    &pending_model,
                    &mut pending_usage,
                    &mut pending_assistant_ts,
                );
                let (text, _) = extract_kimi_parts(payload.get("user_input"));
                if let Some(ref t) = ts_iso {
                    info.turn_timestamps_iso.push(t.clone());
                }
                if !text.is_empty() && !is_synthetic_checkpoint_user_prompt(&text) {
                    if info.first_turn_user_text.is_none() {
                        info.first_turn_user_text = Some(text.clone());
                    }
                    let seq = (info.fallback_turns.len() as u64) + 1;
                    info.fallback_turns.push(ExportedTurn {
                        step_index: Some(seq),
                        role: TurnRole::User,
                        turn_type: TurnType::Message,
                        content: text,
                        thinking: None,
                        tool_calls: Vec::new(),
                        model: None,
                        status: TurnStatus::Completed,
                        usage: None,
                        code_provenance: None,
                        created_at: ts_iso.unwrap_or_else(now_iso),
                        native_turn_id: None,
                        native_parent_turn_id: None,
                        metadata: None,
                    });
                }
            }
            "StatusUpdate" => {
                if let Some(m) = payload
                    .get("model")
                    .or_else(|| payload.get("model_name"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    models_set.insert(m.to_string());
                    pending_model = Some(m.to_string());
                }
                if let Some(tu) = payload.get("token_usage").and_then(Value::as_object) {
                    let input_other = tu.get("input_other").and_then(Value::as_u64).unwrap_or(0);
                    let input_cache_read = tu
                        .get("input_cache_read")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let input_tokens = tu.get("input_tokens").and_then(Value::as_u64).or_else(|| {
                        let sum = input_other + input_cache_read;
                        if sum > 0 { Some(sum) } else { None }
                    });
                    let output_tokens = tu
                        .get("output")
                        .or_else(|| tu.get("output_tokens"))
                        .and_then(Value::as_u64);
                    if input_tokens.is_some() || output_tokens.is_some() {
                        pending_usage = Some(TokenUsage {
                            input_tokens,
                            output_tokens,
                            cache_read_tokens: if input_cache_read > 0 {
                                Some(input_cache_read)
                            } else {
                                None
                            },
                            total_tokens: Some(
                                input_tokens.unwrap_or(0) + output_tokens.unwrap_or(0),
                            ),
                        });
                    }
                }
            }
            "TextPart" => {
                if let Some(text) = payload.get("text").and_then(Value::as_str) {
                    if pending_assistant_ts.is_none() {
                        pending_assistant_ts = ts_iso;
                    }
                    pending_texts.push(text.to_string());
                }
            }
            "ThinkPart" => {
                if let Some(think) = payload.get("think").and_then(Value::as_str) {
                    if pending_assistant_ts.is_none() {
                        pending_assistant_ts = ts_iso;
                    }
                    pending_thinks.push(think.to_string());
                }
            }
            "ContentPart" => {
                if pending_assistant_ts.is_none() {
                    pending_assistant_ts = ts_iso;
                }
                match payload.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        if let Some(text) = payload.get("text").and_then(Value::as_str) {
                            pending_texts.push(text.to_string());
                        }
                    }
                    Some("think") => {
                        if let Some(think) = payload.get("think").and_then(Value::as_str) {
                            pending_thinks.push(think.to_string());
                        }
                    }
                    _ => {}
                }
            }
            "ToolCall" => {
                if pending_assistant_ts.is_none() {
                    pending_assistant_ts = ts_iso;
                }
                let fn_obj = payload.get("function").and_then(Value::as_object);
                let name = fn_obj
                    .and_then(|f| f.get("name"))
                    .or_else(|| payload.get("name"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if let Some(tool_name) = name {
                    let id = payload
                        .get("id")
                        .and_then(Value::as_str)
                        .map(ToString::to_string);
                    let args = parse_tool_call_args(
                        fn_obj
                            .and_then(|f| f.get("arguments"))
                            .or_else(|| payload.get("arguments")),
                    );
                    let tc_idx = pending_tool_calls.len();
                    if let Some(ref cid) = id {
                        pending_tool_idx.insert(cid.clone(), tc_idx);
                    }
                    pending_tool_calls.push(ToolCall {
                        id,
                        name: tool_name.to_string(),
                        arguments: args,
                        output: None,
                        error: None,
                    });
                }
            }
            "ToolResult" => {
                if let (Some(tc_id), Some(ret_val)) = (
                    payload.get("tool_call_id").and_then(Value::as_str),
                    payload.get("return_value").and_then(Value::as_object),
                ) {
                    let output = ret_val
                        .get("output")
                        .or_else(|| ret_val.get("message"))
                        .filter(|v| !v.is_null())
                        .cloned();
                    let is_err = ret_val
                        .get("is_error")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let err_msg = if is_err {
                        ret_val
                            .get("message")
                            .and_then(Value::as_str)
                            .map(ToString::to_string)
                    } else {
                        None
                    };

                    if let Some(&tc_idx) = pending_tool_idx.get(tc_id) {
                        if let Some(tc) = pending_tool_calls.get_mut(tc_idx) {
                            if output.is_some() {
                                tc.output = output;
                            }
                            if err_msg.is_some() {
                                tc.error = err_msg;
                            }
                        }
                    } else if let Some(&(t_idx, tc_idx)) = flushed_tool_idx.get(tc_id) {
                        if let Some(turn) = info.fallback_turns.get_mut(t_idx) {
                            if let Some(tc) = turn.tool_calls.get_mut(tc_idx) {
                                if output.is_some() {
                                    tc.output = output;
                                }
                                if err_msg.is_some() {
                                    tc.error = err_msg;
                                }
                            }
                        }
                    }
                }
            }
            "StepBegin" | "TurnEnd" => {
                flush_fallback_assistant(
                    &mut info,
                    &mut pending_texts,
                    &mut pending_thinks,
                    &mut pending_tool_calls,
                    &mut pending_tool_idx,
                    &mut flushed_tool_idx,
                    &pending_model,
                    &mut pending_usage,
                    &mut pending_assistant_ts,
                );
            }
            _ => {}
        }
    }

    flush_fallback_assistant(
        &mut info,
        &mut pending_texts,
        &mut pending_thinks,
        &mut pending_tool_calls,
        &mut pending_tool_idx,
        &mut flushed_tool_idx,
        &pending_model,
        &mut pending_usage,
        &mut pending_assistant_ts,
    );
    info.models_used = models_set.into_iter().collect();
    info
}

#[derive(Debug, Clone)]
pub struct ParsedKimiSession {
    pub session_id: String,
    pub session_dir: PathBuf,
    pub work_dir_key: String,
    pub cwd: Option<String>,
    pub title: String,
    pub turns: Vec<ExportedTurn>,
    pub models_used: Vec<String>,
    pub first_timestamp: String,
    pub last_timestamp: String,
    pub archived: bool,
    pub mtime_ms: Option<i64>,
}

pub fn parse_kimi_session_dir(
    session_dir: &Path,
    session_id: &str,
    work_dir_key: &str,
    resolved_work_dir: Option<&str>,
    opts: &ExportOptions,
) -> ParsedKimiSession {
    let state_info = read_kimi_session_state(session_dir);
    let cwd = resolved_work_dir
        .map(ToString::to_string)
        .or(state_info.work_dir);
    let wire_path = find_session_wire_file(session_dir);
    let wire_info = parse_kimi_wire_file(wire_path.as_deref());
    let context_path = session_dir.join("context.jsonl");

    let (fallback_mtime_iso, mtime_ms) = if context_path.is_file() {
        (safe_stat_mtime_iso(&context_path), safe_stat_mtime_ms(&context_path))
    } else if let Some(ref wp) = wire_path {
        (safe_stat_mtime_iso(wp), safe_stat_mtime_ms(wp))
    } else {
        (
            state_info.wire_mtime_iso.clone().unwrap_or_else(now_iso),
            safe_stat_mtime_ms(session_dir),
        )
    };

    if !context_path.is_file() {
        let turns = wire_info.fallback_turns;
        let first_user = turns
            .iter()
            .find(|t| t.role == TurnRole::User)
            .map(|t| t.content.clone())
            .or(wire_info.first_turn_user_text);
        let title = derive_session_title(
            &[state_info.title.as_deref(), first_user.as_deref()],
            "Kimi",
            session_id,
        );
        return ParsedKimiSession {
            session_id: session_id.to_string(),
            session_dir: session_dir.to_path_buf(),
            work_dir_key: work_dir_key.to_string(),
            cwd,
            title,
            turns,
            models_used: wire_info.models_used,
            first_timestamp: wire_info
                .first_timestamp_iso
                .unwrap_or_else(|| fallback_mtime_iso.clone()),
            last_timestamp: wire_info
                .last_timestamp_iso
                .or(state_info.wire_mtime_iso)
                .unwrap_or(fallback_mtime_iso),
            archived: state_info.archived,
            mtime_ms,
        };
    }

    let raw_context = fs::read_to_string(&context_path).unwrap_or_default();
    let mut turns: Vec<ExportedTurn> = Vec::new();
    let mut tool_call_index: HashMap<String, (usize, usize)> = HashMap::new();
    let mut first_user_text: Option<String> = None;
    let mut user_turn_idx: usize = 0;
    let mut current_turn_iso = wire_info
        .first_timestamp_iso
        .clone()
        .unwrap_or_else(|| fallback_mtime_iso.clone());
    let mut seq: u64 = 0;

    for line in raw_context.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(Value::Object(entry)) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let Some(role) = entry.get("role").and_then(Value::as_str) else {
            continue;
        };

        match role {
            "_system_prompt" => {
                if opts.include_system_messages {
                    if let Some(s) = entry
                        .get("content")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        seq += 1;
                        turns.push(ExportedTurn {
                            step_index: Some(seq),
                            role: TurnRole::System,
                            turn_type: TurnType::SystemEvent,
                            content: s.to_string(),
                            thinking: None,
                            tool_calls: Vec::new(),
                            model: None,
                            status: TurnStatus::Completed,
                            usage: None,
                            code_provenance: None,
                            created_at: current_turn_iso.clone(),
                            native_turn_id: None,
                            native_parent_turn_id: None,
                            metadata: None,
                        });
                    }
                }
            }
            "_checkpoint" => {}
            "_usage" => {
                if let Some(tok) = entry.get("token_count").and_then(Value::as_u64).filter(|&n| n > 0) {
                    for t in turns.iter_mut().rev() {
                        if t.role == TurnRole::Assistant {
                            match t.usage.as_mut() {
                                None => {
                                    t.usage = Some(TokenUsage {
                                        input_tokens: None,
                                        output_tokens: None,
                                        cache_read_tokens: None,
                                        total_tokens: Some(tok),
                                    });
                                }
                                Some(u) if u.total_tokens.is_none() => {
                                    u.total_tokens = Some(tok);
                                }
                                _ => {}
                            }
                            break;
                        }
                    }
                }
            }
            "user" => {
                let (text, _) = extract_kimi_parts(entry.get("content"));
                if text.is_empty() {
                    continue;
                }
                let is_synth = is_synthetic_checkpoint_user_prompt(&text);
                if is_synth && !opts.include_system_messages {
                    continue;
                }
                if let Some(wire_ts) = wire_info.turn_timestamps_iso.get(user_turn_idx) {
                    current_turn_iso = wire_ts.clone();
                }
                user_turn_idx += 1;

                if first_user_text.is_none() && !is_synth {
                    first_user_text = Some(text.clone());
                }

                seq += 1;
                turns.push(ExportedTurn {
                    step_index: Some(seq),
                    role: TurnRole::User,
                    turn_type: TurnType::Message,
                    content: text,
                    thinking: None,
                    tool_calls: Vec::new(),
                    model: None,
                    status: TurnStatus::Completed,
                    usage: None,
                    code_provenance: None,
                    created_at: current_turn_iso.clone(),
                    native_turn_id: None,
                    native_parent_turn_id: None,
                    metadata: None,
                });
            }
            "assistant" => {
                let (text, thinking) = extract_kimi_parts(entry.get("content"));
                let mut tool_calls: Vec<ToolCall> = Vec::new();
                if let Some(arr) = entry.get("tool_calls").and_then(Value::as_array) {
                    for item in arr {
                        let Some(raw_tc) = item.as_object() else {
                            continue;
                        };
                        let fn_obj = raw_tc.get("function").and_then(Value::as_object);
                        let Some(name) = fn_obj
                            .and_then(|f| f.get("name"))
                            .or_else(|| raw_tc.get("name"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        else {
                            continue;
                        };
                        let id = raw_tc
                            .get("id")
                            .and_then(Value::as_str)
                            .map(ToString::to_string);
                        let arguments = parse_tool_call_args(
                            fn_obj
                                .and_then(|f| f.get("arguments"))
                                .or_else(|| raw_tc.get("arguments")),
                        );
                        tool_calls.push(ToolCall {
                            id,
                            name: name.to_string(),
                            arguments,
                            output: None,
                            error: None,
                        });
                    }
                }

                if text.is_empty() && thinking.is_none() && tool_calls.is_empty() {
                    continue;
                }

                let is_tool_only = text.is_empty() && !tool_calls.is_empty();
                let final_content = if !text.is_empty() {
                    text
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
                    role: TurnRole::Assistant,
                    turn_type: if is_tool_only {
                        TurnType::ToolCall
                    } else {
                        TurnType::Message
                    },
                    content: final_content,
                    thinking,
                    tool_calls,
                    model: wire_info.models_used.first().cloned(),
                    status: TurnStatus::Completed,
                    usage: None,
                    code_provenance: None,
                    created_at: current_turn_iso.clone(),
                    native_turn_id: None,
                    native_parent_turn_id: None,
                    metadata: None,
                });
            }
            "tool" => {
                let (text, _) = extract_kimi_parts(entry.get("content"));
                if let Some(tc_id) = entry.get("tool_call_id").and_then(Value::as_str) {
                    if !text.is_empty() {
                        if let Some(&(t_idx, tc_idx)) = tool_call_index.get(tc_id) {
                            if let Some(turn) = turns.get_mut(t_idx) {
                                if let Some(tc) = turn.tool_calls.get_mut(tc_idx) {
                                    tc.output = Some(Value::String(text.clone()));
                                }
                            }
                        }
                    }
                }
                if opts.include_tool_results && !text.is_empty() {
                    seq += 1;
                    turns.push(ExportedTurn {
                        step_index: Some(seq),
                        role: TurnRole::Tool,
                        turn_type: TurnType::ToolResult,
                        content: text,
                        thinking: None,
                        tool_calls: Vec::new(),
                        model: None,
                        status: TurnStatus::Completed,
                        usage: None,
                        code_provenance: None,
                        created_at: current_turn_iso.clone(),
                        native_turn_id: None,
                        native_parent_turn_id: None,
                        metadata: None,
                    });
                }
            }
            _ => {}
        }
    }

    let final_turns = if turns.is_empty() {
        wire_info.fallback_turns
    } else {
        turns
    };
    let resolved_first_user = first_user_text
        .or_else(|| {
            final_turns
                .iter()
                .find(|t| t.role == TurnRole::User)
                .map(|t| t.content.clone())
        })
        .or(wire_info.first_turn_user_text);

    let title = derive_session_title(
        &[state_info.title.as_deref(), resolved_first_user.as_deref()],
        "Kimi",
        session_id,
    );
    let first_timestamp = wire_info
        .first_timestamp_iso
        .or_else(|| final_turns.first().map(|t| t.created_at.clone()))
        .unwrap_or_else(|| fallback_mtime_iso.clone());
    let last_timestamp = wire_info
        .last_timestamp_iso
        .or(state_info.wire_mtime_iso)
        .or_else(|| final_turns.last().map(|t| t.created_at.clone()))
        .unwrap_or(fallback_mtime_iso);

    ParsedKimiSession {
        session_id: session_id.to_string(),
        session_dir: session_dir.to_path_buf(),
        work_dir_key: work_dir_key.to_string(),
        cwd,
        title,
        turns: final_turns,
        models_used: wire_info.models_used,
        first_timestamp,
        last_timestamp,
        archived: state_info.archived,
        mtime_ms,
    }
}

// ---------------------------------------------------------------------------
// Native 4-File Atomic Restore (`context.jsonl`, `wire.jsonl`, `state.json`, `kimi.json`)
// ---------------------------------------------------------------------------

fn is_synthetic_tool_placeholder(content: &str) -> bool {
    let trimmed = content.trim();
    trimmed.starts_with("[Tool call") && trimmed.ends_with(']')
}

fn write_kimi_native_session(
    session_dir: &Path,
    snapshot: &HydratedHeadSnapshot,
) -> AdapterResult<PathBuf> {
    fs::create_dir_all(session_dir)?;

    let mut context_lines: Vec<String> = Vec::new();
    let mut wire_lines: Vec<String> = vec![serde_json::to_string(&json!({
        "type": "metadata",
        "protocol_version": "1.3",
    }))?];

    let mut checkpoint_id: u64 = 0;
    let mut step_number: u64 = 0;
    let mut last_unix_ts = iso_to_unix_seconds(&snapshot.snapshot.created_at);
    let mut open_turn_in_wire = false;

    for turn in &snapshot.turns {
        let ts_sec = iso_to_unix_seconds(&turn.created_at);
        last_unix_ts = ts_sec;

        if turn.role == TurnRole::User {
            if open_turn_in_wire {
                wire_lines.push(serde_json::to_string(&json!({
                    "timestamp": ts_sec,
                    "message": { "type": "TurnEnd", "payload": {} },
                }))?);
            }

            context_lines.push(serde_json::to_string(&json!({
                "role": "_checkpoint",
                "id": checkpoint_id,
            }))?);
            checkpoint_id += 1;

            context_lines.push(serde_json::to_string(&json!({
                "role": "user",
                "content": turn.content,
            }))?);

            wire_lines.push(serde_json::to_string(&json!({
                "timestamp": ts_sec,
                "message": {
                    "type": "TurnBegin",
                    "payload": { "user_input": turn.content },
                }
            }))?);
            open_turn_in_wire = true;
            step_number = 0;
            continue;
        }

        if turn.role == TurnRole::Assistant {
            step_number += 1;
            wire_lines.push(serde_json::to_string(&json!({
                "timestamp": ts_sec,
                "message": {
                    "type": "StepBegin",
                    "payload": { "n": step_number },
                }
            }))?);

            if turn.model.is_some() || turn.usage.is_some() {
                let mut status_payload = Map::new();
                if let Some(ref model) = turn.model {
                    status_payload.insert("model".to_string(), Value::String(model.clone()));
                }
                if let Some(ref usage) = turn.usage {
                    let input = usage.input_tokens.unwrap_or(0);
                    let cache_read = usage.cache_read_tokens.unwrap_or(0);
                    let output = usage.output_tokens.unwrap_or(0);
                    status_payload.insert(
                        "token_usage".to_string(),
                        json!({
                            "input_other": input.saturating_sub(cache_read),
                            "input_cache_read": cache_read,
                            "output": output,
                        }),
                    );
                }
                wire_lines.push(serde_json::to_string(&json!({
                    "timestamp": ts_sec,
                    "message": {
                        "type": "StatusUpdate",
                        "payload": Value::Object(status_payload),
                    }
                }))?);
            }

            let mut content_parts: Vec<Value> = Vec::new();
            if let Some(ref thinking) = turn.thinking {
                if !thinking.trim().is_empty() {
                    content_parts.push(json!({ "type": "think", "think": thinking }));
                    wire_lines.push(serde_json::to_string(&json!({
                        "timestamp": ts_sec,
                        "message": {
                            "type": "ThinkPart",
                            "payload": { "type": "think", "think": thinking },
                        }
                    }))?);
                }
            }

            let visible_text =
                if !turn.tool_calls.is_empty() && is_synthetic_tool_placeholder(&turn.content) {
                    ""
                } else {
                    turn.content.as_str()
                };
            if !visible_text.trim().is_empty() {
                content_parts.push(json!({ "type": "text", "text": visible_text }));
                wire_lines.push(serde_json::to_string(&json!({
                    "timestamp": ts_sec,
                    "message": {
                        "type": "TextPart",
                        "payload": { "type": "text", "text": visible_text },
                    }
                }))?);
            }

            let mut serialized_tool_calls: Vec<Value> = Vec::new();
            let mut pending_tool_outputs: Vec<(String, String, bool)> = Vec::new();

            for (idx, tc) in turn.tool_calls.iter().enumerate() {
                let call_id = tc
                    .id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .unwrap_or_else(|| format!("call_{}_{}", turn.seq_hint, idx + 1));
                let args_str = match tc.arguments.as_ref() {
                    Some(Value::String(s)) => s.clone(),
                    Some(other) => serde_json::to_string(other).unwrap_or_else(|_| "{}".to_string()),
                    None => "{}".to_string(),
                };
                let tc_json = json!({
                    "type": "function",
                    "id": call_id,
                    "function": {
                        "name": tc.name,
                        "arguments": args_str,
                    }
                });
                serialized_tool_calls.push(tc_json.clone());
                wire_lines.push(serde_json::to_string(&json!({
                    "timestamp": ts_sec,
                    "message": {
                        "type": "ToolCall",
                        "payload": tc_json,
                    }
                }))?);

                let out_text = if let Some(ref out) = tc.output {
                    match out {
                        Value::String(s) => s.clone(),
                        other => serde_json::to_string(other).unwrap_or_else(|_| "OK".to_string()),
                    }
                } else if let Some(ref err) = tc.error {
                    err.clone()
                } else {
                    "OK".to_string()
                };
                pending_tool_outputs.push((call_id, out_text, tc.error.is_some()));
            }

            let content_value = if content_parts.len() == 1
                && content_parts[0].get("type").and_then(Value::as_str) == Some("text")
            {
                content_parts[0]
                    .get("text")
                    .cloned()
                    .unwrap_or(Value::String(String::new()))
            } else {
                Value::Array(content_parts)
            };

            let mut assistant_rec = Map::new();
            assistant_rec.insert("role".to_string(), Value::String("assistant".to_string()));
            assistant_rec.insert("content".to_string(), content_value);
            if !serialized_tool_calls.is_empty() {
                assistant_rec.insert("tool_calls".to_string(), Value::Array(serialized_tool_calls));
            }
            context_lines.push(serde_json::to_string(&Value::Object(assistant_rec))?);

            for (call_id, out_text, is_error) in pending_tool_outputs {
                context_lines.push(serde_json::to_string(&json!({
                    "role": "tool",
                    "tool_call_id": call_id,
                    "content": out_text,
                }))?);
                wire_lines.push(serde_json::to_string(&json!({
                    "timestamp": ts_sec,
                    "message": {
                        "type": "ToolResult",
                        "payload": {
                            "tool_call_id": call_id,
                            "return_value": {
                                "is_error": is_error,
                                "output": out_text,
                                "message": if is_error { out_text.as_str() } else { "" },
                                "display": [],
                            }
                        }
                    }
                }))?);
            }

            if let Some(total) = turn.usage.as_ref().and_then(|u| u.total_tokens).filter(|&t| t > 0)
            {
                context_lines.push(serde_json::to_string(&json!({
                    "role": "_usage",
                    "token_count": total,
                }))?);
            }
        }
    }

    if open_turn_in_wire {
        wire_lines.push(serde_json::to_string(&json!({
            "timestamp": last_unix_ts,
            "message": { "type": "TurnEnd", "payload": {} },
        }))?);
    }

    let context_file = session_dir.join("context.jsonl");
    let wire_file = session_dir.join("wire.jsonl");
    let state_file = session_dir.join("state.json");

    let mut ctx_payload = context_lines.join("\n");
    ctx_payload.push('\n');
    atomic_write_file(&context_file, ctx_payload.as_bytes())?;

    let mut wire_payload = wire_lines.join("\n");
    wire_payload.push('\n');
    atomic_write_file(&wire_file, wire_payload.as_bytes())?;

    let state_payload = serde_json::to_string_pretty(&json!({
        "version": 1,
        "approval": {
            "yolo": false,
            "afk": false,
            "auto_approve_actions": [],
        },
        "additional_dirs": [],
        "custom_title": snapshot.session.title,
        "title_generated": true,
        "title_generate_attempts": 1,
        "plan_mode": false,
        "plan_session_id": Value::Null,
        "plan_slug": Value::Null,
        "wire_mtime": last_unix_ts,
        "archived": false,
        "archived_at": Value::Null,
        "auto_archive_exempt": false,
        "todos": [],
    }))?;
    atomic_write_file(&state_file, format!("{state_payload}\n").as_bytes())?;

    Ok(context_file)
}

#[async_trait::async_trait]
impl HarnessAdapter for KimiAdapter {
    fn id(&self) -> HarnessId {
        HarnessId::Kimi
    }

    fn display_name(&self) -> &'static str {
        "Kimi CLI"
    }

    async fn detect(&self, env: &AdapterEnv) -> AdapterResult<HarnessDetection> {
        for root in self.candidate_roots(env) {
            if env.is_tcc_protected(&root) {
                continue;
            }
            let sessions = root.join("sessions");
            if sessions.is_dir() {
                return Ok(HarnessDetection {
                    harness: self.id(),
                    display_name: self.display_name().to_string(),
                    detected: true,
                    data_dir: Some(sessions),
                    details: None,
                });
            }
            if root.exists() {
                return Ok(HarnessDetection {
                    harness: self.id(),
                    display_name: self.display_name().to_string(),
                    detected: true,
                    data_dir: Some(root),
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

        let discovered = self.collect_all_session_dirs(&env, filter.project_path.as_deref());
        let mut summaries = Vec::new();

        for item in discovered {
            let parsed = parse_kimi_session_dir(
                &item.session_dir,
                &item.session_id,
                &item.work_dir_key,
                item.resolved_work_dir.as_deref(),
                &default_opts,
            );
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
            let updated_mtime_ms = parse_timestamp_ms(&parsed.last_timestamp).or(parsed.mtime_ms);
            if let (Some(cutoff), Some(actual)) = (filter.modified_after_ms, updated_mtime_ms) {
                if actual < cutoff {
                    continue;
                }
            }

            summaries.push(LiveSessionSummary {
                harness: self.id(),
                conversation_id: parsed.session_id,
                title: parsed.title,
                workspace_paths: parsed.cwd.iter().cloned().collect(),
                project_path: parsed.cwd,
                updated_at: parsed.last_timestamp,
                updated_mtime_ms,
                step_count: Some(parsed.turns.len() as u64),
                status: Some(if parsed.archived {
                    "archived".to_string()
                } else {
                    "idle".to_string()
                }),
                harness_project_id: Some(parsed.work_dir_key),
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
        let discovered = self.collect_all_session_dirs(&env, None);

        let mut matched: Option<ParsedKimiSession> = None;
        for item in discovered {
            if item.session_id == conversation_id {
                matched = Some(parse_kimi_session_dir(
                    &item.session_dir,
                    &item.session_id,
                    &item.work_dir_key,
                    item.resolved_work_dir.as_deref(),
                    opts,
                ));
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
        let mut meta = Map::new();
        meta.insert(
            "kimiWorkDirKey".to_string(),
            Value::String(m.work_dir_key.clone()),
        );
        if !m.models_used.is_empty() {
            meta.insert("modelsUsed".to_string(), json!(m.models_used));
        }

        Ok(ExportedSession {
            harness: self.id(),
            conversation_id: m.session_id,
            title: m.title,
            workspace_paths: m.cwd.iter().cloned().collect(),
            project_path: m.cwd,
            code_commit_sha: None,
            code_branch: None,
            tags: vec!["kimi".to_string()],
            created_at: m.first_timestamp,
            updated_at: m.last_timestamp,
            turns,
            artifacts: Vec::new(),
            context_markdown: Some(context_md),
            metadata: Some(Value::Object(meta)),
        })
    }

    async fn restore_head(
        &self,
        snapshot: &HydratedHeadSnapshot,
        opts: &RestoreOptions,
    ) -> AdapterResult<RestoreResult> {
        let env = opts.effective_env();
        let target_cwd_str = opts
            .target_project_path
            .as_deref()
            .map(|p| canonicalize_path_str(&env, &p.to_string_lossy()))
            .unwrap_or_else(|| canonicalize_path_str(&env, &env.home_dir.to_string_lossy()));

        if opts.mode == RestoreMode::Handoff || opts.dry_run {
            let cwd_for_cmd = target_cwd_str.clone();
            return create_handoff_restore(
                self.id(),
                self.display_name(),
                snapshot,
                opts,
                Some(move |handoff_path: &Path, _cwd: &Path| {
                    format!(
                        "cd {} && kimi --work-dir {} --prompt \"Read {} and continue the restored session.\"",
                        shell_quote_double(&cwd_for_cmd),
                        shell_quote_double(&cwd_for_cmd),
                        handoff_path.display()
                    )
                }),
                None,
            );
        }

        let (kimi_dir, _) = self.resolve_dirs(&env);
        if env.is_tcc_protected(&kimi_dir) {
            return Err(AdapterError::TccProtectedPath {
                path: kimi_dir.display().to_string(),
            });
        }

        let handoff_bundle = materialize_handoff_bundle(&env, snapshot, opts.out_dir.as_deref())?;

        // Strict shell-metacharacter & path-traversal guard on explicit target_conversation_id;
        // if reusing source_conversation_id, only reuse when strictly safe, else mint fresh UUIDv4.
        let session_id = if let Some(explicit) = opts.target_conversation_id.as_deref() {
            sanitize_kimi_session_id(explicit)?
        } else {
            let candidate = snapshot
                .head
                .source_conversation_id
                .as_deref()
                .or(snapshot.session.origin_conversation_id.as_deref());
            if snapshot.head.harness == HarnessId::Kimi {
                if let Some(cid) = candidate.filter(|c| is_safe_id(c)) {
                    sanitize_kimi_session_id(cid)?
                } else {
                    Uuid::new_v4().to_string()
                }
            } else {
                Uuid::new_v4().to_string()
            }
        };

        let work_dir_hash = encode_kimi_work_dir_hash(&env, &target_cwd_str, "local");
        let target_session_dir = kimi_dir.join("sessions").join(&work_dir_hash).join(&session_id);
        let target_context_file = target_session_dir.join("context.jsonl");
        let target_wire_file = target_session_dir.join("wire.jsonl");

        if (target_context_file.is_file() || target_wire_file.is_file()) && !opts.force {
            return Err(AdapterError::RestoreFailed {
                harness: self.id(),
                message: format!(
                    "Kimi CLI session already exists at \"{}\". Pass force to overwrite it safely.",
                    target_session_dir.display()
                ),
            });
        }

        let native_path = write_kimi_native_session(&target_session_dir, snapshot)?;
        upsert_kimi_work_dir_meta(&env, &kimi_dir, &target_cwd_str, &session_id)?;

        let launch_command = format!(
            "cd {} && kimi --work-dir {} --session {session_id}",
            shell_quote_double(&target_cwd_str),
            shell_quote_double(&target_cwd_str)
        );
        let instructions = format!(
            "Wrote native Kimi CLI session ({} turn(s)) to: {}\nResume natively with full replay history: {launch_command}",
            snapshot.turns.len(),
            target_session_dir.display()
        );

        Ok(RestoreResult {
            harness: self.id(),
            mode: RestoreMode::Native,
            conversation_id: Some(session_id),
            native_path: Some(native_path),
            backup_path: None,
            handoff_path: Some(handoff_bundle.handoff_path),
            launch_command: Some(launch_command),
            instructions,
            warnings: Vec::new(),
        })
    }
}
