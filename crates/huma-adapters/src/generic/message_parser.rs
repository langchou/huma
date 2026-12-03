use crate::generic::utils::{
    extract_text_from_json, normalize_timestamp, normalize_usage, now_iso,
};
use crate::types::{ExportOptions, ExportedTurn};
use huma_core::ids::HarnessId;
use huma_core::model::{ToolCall, TurnRole, TurnStatus, TurnType};
use serde_json::{Map, Value};
use std::collections::{BTreeSet, HashMap};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolResultAttachment {
    pub tool_call_id: Option<String>,
    pub output: Option<Value>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedMessageParts {
    pub content: String,
    pub thinking: Option<String>,
    pub tool_calls: Vec<ToolCall>,
    pub tool_results: Vec<ToolResultAttachment>,
    pub tool_results_only: bool,
}

pub fn normalize_generic_role(raw: Option<&str>) -> Option<TurnRole> {
    let lower = raw?.trim().to_ascii_lowercase();
    match lower.as_str() {
        "user" | "human" | "user_message" => Some(TurnRole::User),
        "assistant" | "model" | "bot" | "ai" | "assistant_message" => Some(TurnRole::Assistant),
        "tool" | "tool_result" | "toolresult" => Some(TurnRole::Tool),
        "system" | "developer" => Some(TurnRole::System),
        _ => None,
    }
}

pub fn normalize_generic_status(raw: Option<&str>) -> TurnStatus {
    let Some(s) = raw else {
        return TurnStatus::Completed;
    };
    match s.trim().to_ascii_lowercase().as_str() {
        "error" | "failed" => TurnStatus::Error,
        "cancelled" | "canceled" | "aborted" => TurnStatus::Cancelled,
        "in_progress" | "running" | "streaming" => TurnStatus::InProgress,
        _ => TurnStatus::Completed,
    }
}

fn parse_maybe_json_value(val: &Value) -> Value {
    if let Some(s) = val.as_str() {
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            if let Ok(parsed) = serde_json::from_str::<Value>(trimmed) {
                return parsed;
            }
        }
    }
    val.clone()
}

/// Extracts visible text, thinking/reasoning, tool calls, and tool results from Anthropic-style
/// block arrays, OpenAI-style `tool_calls` arrays (or JSON strings), or plain string content.
pub fn extract_generic_message_parts(
    raw: &Map<String, Value>,
    opts: &ExportOptions,
) -> ExtractedMessageParts {
    let mut text_parts: Vec<String> = Vec::new();
    let mut thinking_parts: Vec<String> = Vec::new();
    let mut tool_calls: Vec<ToolCall> = Vec::new();
    let mut tool_results: Vec<ToolResultAttachment> = Vec::new();
    let mut saw_tool_result = false;

    for key in [
        "thinking",
        "reasoning",
        "reasoning_content",
        "reasoningContent",
    ] {
        if let Some(s) = raw.get(key).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                thinking_parts.push(trimmed.to_string());
                break;
            }
        }
    }

    let content_val = raw
        .get("content")
        .or_else(|| raw.get("parts"))
        .or_else(|| raw.get("text"));

    match content_val {
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                text_parts.push(trimmed.to_string());
            }
        }
        Some(Value::Array(blocks)) => {
            for block in blocks {
                if let Some(s) = block.as_str() {
                    let trimmed = s.trim();
                    if !trimmed.is_empty() {
                        text_parts.push(trimmed.to_string());
                    }
                    continue;
                }
                let Some(b) = block.as_object() else {
                    continue;
                };
                let b_type = b
                    .get("type")
                    .and_then(Value::as_str)
                    .map(|s| s.to_ascii_lowercase())
                    .unwrap_or_default();

                match b_type.as_str() {
                    "thinking" | "reasoning" | "reasoning_text" | "thought" => {
                        let t = b
                            .get("thinking")
                            .and_then(Value::as_str)
                            .or_else(|| b.get("text").and_then(Value::as_str))
                            .or_else(|| b.get("reasoning").and_then(Value::as_str))
                            .unwrap_or("");
                        if !t.trim().is_empty() {
                            thinking_parts.push(t.trim().to_string());
                        }
                    }
                    "tool_use" | "toolcall" | "tool_call" | "function_call" => {
                        let name = b
                            .get("name")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .unwrap_or("");
                        if !name.is_empty() {
                            let args = b
                                .get("input")
                                .or_else(|| b.get("arguments"))
                                .or_else(|| b.get("args"))
                                .map(parse_maybe_json_value);
                            let id = b
                                .get("id")
                                .and_then(Value::as_str)
                                .or_else(|| b.get("call_id").and_then(Value::as_str))
                                .map(ToString::to_string);
                            tool_calls.push(ToolCall {
                                id,
                                name: name.to_string(),
                                arguments: args,
                                output: None,
                                error: None,
                            });
                        }
                    }
                    "tool_result" | "function_result" => {
                        saw_tool_result = true;
                        let call_id = b
                            .get("tool_use_id")
                            .or_else(|| b.get("tool_call_id"))
                            .or_else(|| b.get("toolCallId"))
                            .or_else(|| b.get("call_id"))
                            .and_then(Value::as_str)
                            .map(ToString::to_string);
                        let raw_out = b
                            .get("content")
                            .or_else(|| b.get("output"))
                            .or_else(|| b.get("result"));
                        let out_text = raw_out
                            .map(|v| extract_text_from_json(v).trim().to_string())
                            .unwrap_or_default();
                        let is_error = b
                            .get("is_error")
                            .or_else(|| b.get("isError"))
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        let error_str = b
                            .get("error")
                            .and_then(Value::as_str)
                            .map(ToString::to_string)
                            .or_else(|| {
                                if is_error && !out_text.is_empty() {
                                    Some(out_text.clone())
                                } else {
                                    None
                                }
                            });
                        tool_results.push(ToolResultAttachment {
                            tool_call_id: call_id,
                            output: if !out_text.is_empty() {
                                Some(Value::String(out_text.clone()))
                            } else {
                                raw_out.cloned()
                            },
                            error: error_str,
                        });
                        if opts.include_tool_results && !out_text.is_empty() {
                            text_parts.push(out_text);
                        }
                    }
                    _ => {
                        let txt = b
                            .get("text")
                            .and_then(Value::as_str)
                            .or_else(|| b.get("content").and_then(Value::as_str))
                            .unwrap_or("");
                        if !txt.trim().is_empty() {
                            text_parts.push(txt.trim().to_string());
                        }
                    }
                }
            }
        }
        Some(other @ Value::Object(_)) => {
            let extracted = extract_text_from_json(other);
            if !extracted.trim().is_empty() {
                text_parts.push(extracted.trim().to_string());
            }
        }
        _ => {}
    }

    // OpenAI / generic `toolCalls` or `tool_calls` array (or JSON-encoded string)
    let raw_tool_calls: Vec<Value> = if let Some(arr) = raw.get("toolCalls").and_then(Value::as_array)
    {
        arr.clone()
    } else if let Some(arr) = raw.get("tool_calls").and_then(Value::as_array) {
        arr.clone()
    } else if let Some(s) = raw.get("tool_calls").and_then(Value::as_str) {
        serde_json::from_str::<Vec<Value>>(s).unwrap_or_default()
    } else {
        Vec::new()
    };

    for item in raw_tool_calls {
        let Some(tc) = item.as_object() else {
            continue;
        };
        let fn_obj = tc.get("function").and_then(Value::as_object);
        let name = tc
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                fn_obj
                    .and_then(|f| f.get("name"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or("");
        if name.is_empty() {
            continue;
        }
        let args = tc
            .get("arguments")
            .or_else(|| tc.get("args"))
            .or_else(|| tc.get("input"))
            .or_else(|| fn_obj.and_then(|f| f.get("arguments")))
            .map(parse_maybe_json_value);
        let output = tc
            .get("output")
            .or_else(|| tc.get("result"))
            .filter(|v| !v.is_null())
            .cloned();
        let error = tc
            .get("error")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let id = tc
            .get("id")
            .and_then(Value::as_str)
            .or_else(|| tc.get("call_id").and_then(Value::as_str))
            .map(ToString::to_string);
        tool_calls.push(ToolCall {
            id,
            name: name.to_string(),
            arguments: args,
            output,
            error,
        });
    }

    let content = text_parts.join("\n\n").trim().to_string();
    let thinking = if thinking_parts.is_empty() {
        None
    } else {
        Some(thinking_parts.join("\n\n"))
    };
    let tool_results_only =
        saw_tool_result && content.is_empty() && thinking.is_none() && tool_calls.is_empty();

    ExtractedMessageParts {
        content,
        thinking,
        tool_calls,
        tool_results,
        tool_results_only,
    }
}

#[derive(Debug, Clone)]
pub struct GenericParsedMessages {
    pub turns: Vec<ExportedTurn>,
    pub first_user_text: Option<String>,
    pub models_used: Vec<String>,
    pub first_timestamp: Option<String>,
    pub last_timestamp: Option<String>,
}

/// Converts heterogeneous JSON message records into canonical `ExportedTurn`s, automatically
/// pairing `tool_result` outputs back onto prior `ToolCall`s by call ID.
pub fn build_turns_from_generic_records(
    _harness: HarnessId,
    records: &[Value],
    opts: &ExportOptions,
) -> GenericParsedMessages {
    let mut turns: Vec<ExportedTurn> = Vec::new();
    let mut models_set: BTreeSet<String> = BTreeSet::new();
    let mut first_user_text: Option<String> = None;
    let mut first_timestamp: Option<String> = None;
    let mut last_timestamp: Option<String> = None;
    // Map tool_call_id -> (turn_index, tool_call_index) for pairing tool outputs back onto calls
    let mut tool_call_index: HashMap<String, (usize, usize)> = HashMap::new();
    let mut seq: u64 = 0;

    for outer_val in records {
        let Some(outer) = outer_val.as_object() else {
            continue;
        };
        let inner = outer
            .get("message")
            .and_then(Value::as_object)
            .unwrap_or(outer);

        let role_raw = inner
            .get("role")
            .and_then(Value::as_str)
            .or_else(|| outer.get("role").and_then(Value::as_str))
            .or_else(|| outer.get("type").and_then(Value::as_str));
        let Some(role) = normalize_generic_role(role_raw) else {
            continue;
        };

        let extracted = extract_generic_message_parts(inner, opts);

        // Pair block-level tool_results onto prior tool calls even when `include_tool_results == false`
        for tr in &extracted.tool_results {
            if let Some(ref cid) = tr.tool_call_id {
                if let Some(&(t_idx, tc_idx)) = tool_call_index.get(cid) {
                    if let Some(turn) = turns.get_mut(t_idx) {
                        if let Some(tc) = turn.tool_calls.get_mut(tc_idx) {
                            if tc.output.is_none() && tr.output.is_some() {
                                tc.output = tr.output.clone();
                            }
                            if tc.error.is_none() && tr.error.is_some() {
                                tc.error = tr.error.clone();
                            }
                        }
                    }
                }
            }
        }

        // Pair standalone `role == Tool` message onto prior tool call by `tool_call_id`/`toolCallId`
        if role == TurnRole::Tool {
            let call_id = inner
                .get("tool_call_id")
                .or_else(|| inner.get("toolCallId"))
                .or_else(|| outer.get("tool_call_id"))
                .or_else(|| outer.get("toolCallId"))
                .and_then(Value::as_str);
            if let Some(cid) = call_id {
                if let Some(&(t_idx, tc_idx)) = tool_call_index.get(cid) {
                    if let Some(turn) = turns.get_mut(t_idx) {
                        if let Some(tc) = turn.tool_calls.get_mut(tc_idx) {
                            if tc.output.is_none() && !extracted.content.is_empty() {
                                tc.output = Some(Value::String(extracted.content.clone()));
                            }
                            let is_err = inner
                                .get("is_error")
                                .or_else(|| inner.get("isError"))
                                .and_then(Value::as_bool)
                                .unwrap_or(false);
                            if is_err && tc.error.is_none() && !extracted.content.is_empty() {
                                tc.error = Some(extracted.content.clone());
                            }
                        }
                    }
                }
            }
        }

        if role == TurnRole::System && !opts.include_system_messages {
            continue;
        }
        if role == TurnRole::Tool && !opts.include_tool_results {
            continue;
        }

        let ts = outer
            .get("timestamp")
            .and_then(normalize_timestamp)
            .or_else(|| outer.get("createdAt").and_then(normalize_timestamp))
            .or_else(|| outer.get("created_at").and_then(normalize_timestamp))
            .or_else(|| inner.get("timestamp").and_then(normalize_timestamp))
            .or_else(|| inner.get("createdAt").and_then(normalize_timestamp))
            .or_else(|| inner.get("created_at").and_then(normalize_timestamp));

        if let Some(ref t) = ts {
            if first_timestamp.is_none() {
                first_timestamp = Some(t.clone());
            }
            last_timestamp = Some(t.clone());
        }

        if extracted.tool_results_only && !opts.include_tool_results {
            continue;
        }
        if extracted.content.is_empty()
            && extracted.thinking.is_none()
            && extracted.tool_calls.is_empty()
        {
            continue;
        }

        if role == TurnRole::User && first_user_text.is_none() && !extracted.content.is_empty() {
            first_user_text = Some(extracted.content.clone());
        }

        let model = if role == TurnRole::Assistant {
            inner
                .get("model")
                .or_else(|| inner.get("modelId"))
                .or_else(|| inner.get("model_id"))
                .or_else(|| outer.get("model"))
                .or_else(|| outer.get("modelId"))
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
            inner
                .get("usage")
                .and_then(normalize_usage)
                .or_else(|| inner.get("tokens").and_then(normalize_usage))
                .or_else(|| outer.get("usage").and_then(normalize_usage))
                .or_else(|| outer.get("tokens").and_then(normalize_usage))
        } else {
            None
        };

        let is_tool_only = extracted.content.is_empty() && !extracted.tool_calls.is_empty();
        let turn_type = if role == TurnRole::Tool {
            TurnType::ToolResult
        } else if is_tool_only {
            TurnType::ToolCall
        } else {
            TurnType::Message
        };

        let content = if !extracted.content.is_empty() {
            extracted.content
        } else if !extracted.tool_calls.is_empty() {
            let names: Vec<&str> = extracted
                .tool_calls
                .iter()
                .map(|t| t.name.as_str())
                .collect();
            format!("[Tool calls: {}]", names.join(", "))
        } else {
            "[Thinking]".to_string()
        };

        let status_raw = inner
            .get("status")
            .and_then(Value::as_str)
            .or_else(|| outer.get("status").and_then(Value::as_str));

        let native_turn_id = outer
            .get("uuid")
            .or_else(|| outer.get("id"))
            .or_else(|| inner.get("id"))
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let native_parent_turn_id = outer
            .get("parentUuid")
            .or_else(|| outer.get("parentId"))
            .or_else(|| outer.get("parent_id"))
            .and_then(Value::as_str)
            .map(ToString::to_string);

        seq += 1;
        let turn_idx = turns.len();
        for (tc_idx, tc) in extracted.tool_calls.iter().enumerate() {
            if let Some(ref cid) = tc.id {
                tool_call_index.insert(cid.clone(), (turn_idx, tc_idx));
            }
        }

        turns.push(ExportedTurn {
            step_index: Some(seq),
            role,
            turn_type,
            content,
            thinking: extracted.thinking,
            tool_calls: extracted.tool_calls,
            model,
            status: normalize_generic_status(status_raw),
            usage,
            code_provenance: None,
            created_at: ts.unwrap_or_else(now_iso),
            native_turn_id,
            native_parent_turn_id,
            metadata: None,
        });
    }

    GenericParsedMessages {
        turns,
        first_user_text,
        models_used: models_set.into_iter().collect(),
        first_timestamp,
        last_timestamp,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn generic_message_parser_pairs_tools_extracts_thinking_and_synthesizes_placeholders() {
        let records = vec![
            json!({ "role": "human", "content": "Run tests", "timestamp": "2026-12-01T10:00:00Z" }),
            json!({
                "role": "model",
                "model": "claude-sonnet-4",
                "timestamp": "2026-12-01T10:00:05Z",
                "content": [
                    { "type": "thinking", "thinking": "Let me run cargo test." },
                    { "type": "tool_use", "id": "call_1", "name": "run_command", "input": { "cmd": "cargo test" } }
                ]
            }),
            json!({
                "role": "tool",
                "tool_call_id": "call_1",
                "content": "test result: ok. 12 passed"
            }),
            json!({
                "role": "assistant",
                "timestamp": "2026-12-01T10:00:10Z",
                "reasoning_content": "All green!"
            }),
        ];

        let opts = ExportOptions {
            include_tool_results: false,
            include_system_messages: false,
            ..Default::default()
        };
        let parsed = build_turns_from_generic_records(HarnessId::Cursor, &records, &opts);
        assert_eq!(parsed.turns.len(), 3);
        assert_eq!(parsed.turns[0].role, TurnRole::User);
        assert_eq!(parsed.turns[1].turn_type, TurnType::ToolCall);
        assert_eq!(parsed.turns[1].content, "[Tool calls: run_command]");
        assert_eq!(
            parsed.turns[1].thinking.as_deref(),
            Some("Let me run cargo test.")
        );
        assert_eq!(
            parsed.turns[1].tool_calls[0].output,
            Some(Value::String("test result: ok. 12 passed".to_string()))
        );
        assert_eq!(parsed.turns[2].content, "[Thinking]");
        assert_eq!(parsed.turns[2].thinking.as_deref(), Some("All green!"));
    }
}
