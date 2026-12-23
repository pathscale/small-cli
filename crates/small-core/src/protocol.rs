//! Wire protocol serialization and response parsing for OpenAI Chat Completions
//! (including DeepSeek `reasoning_content` pass-back) and Anthropic Messages,
//! with built-in stale tool-output pruning.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use serde_json::{json, Value};

use crate::config::{ProviderEndpoint, PruneConfig, ReasoningEffort, WireFormat};
use crate::http::HttpClient;
use crate::tools::{anthropic_tool_schemas, openai_tool_schemas};
use crate::{Error, Result};

#[derive(Clone, Debug)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

#[derive(Clone, Debug)]
pub enum ChatMessage {
    System(String),
    User(String),
    Assistant {
        text: String,
        reasoning_content: Option<String>,
        tool_calls: Vec<ToolCall>,
    },
    ToolResult {
        call_id: String,
        name: String,
        output: String,
    },
}

#[derive(Clone, Debug)]
pub struct TurnResponse {
    pub text: String,
    pub reasoning_content: Option<String>,
    pub tool_calls: Vec<ToolCall>,
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
}

fn compute_prune_up_to(messages: &[ChatMessage], prune: PruneConfig) -> usize {
    if !prune.enabled {
        return 0;
    }
    if prune.min_tokens > 0 {
        let est_chars: usize = messages
            .iter()
            .map(|m| match m {
                ChatMessage::System(s) | ChatMessage::User(s) => s.len(),
                ChatMessage::Assistant { text, reasoning_content, .. } => {
                    text.len() + reasoning_content.as_ref().map_or(0, String::len)
                }
                ChatMessage::ToolResult { output, .. } => output.len(),
            })
            .sum();
        let est_tokens = est_chars / 4;
        if est_tokens < prune.min_tokens {
            return 0;
        }
    }
    let total_tool_results = messages
        .iter()
        .filter(|m| matches!(m, ChatMessage::ToolResult { .. }))
        .count();
    let chunk = prune.chunk_size.max(1);
    (total_tool_results.saturating_sub(prune.keep_recent) / chunk) * chunk
}

pub fn call_model(
    http: &HttpClient,
    endpoint: &ProviderEndpoint,
    messages: &[ChatMessage],
    effort: Option<ReasoningEffort>,
    prune: PruneConfig,
) -> Result<(TurnResponse, usize)> {
    match endpoint.wire {
        WireFormat::OpenAiChat => call_openai_chat(http, endpoint, messages, effort, prune),
        WireFormat::AnthropicMessages => {
            call_anthropic_messages(http, endpoint, messages, effort, prune)
        }
    }
}

fn call_openai_chat(
    http: &HttpClient,
    endpoint: &ProviderEndpoint,
    messages: &[ChatMessage],
    effort: Option<ReasoningEffort>,
    prune: PruneConfig,
) -> Result<(TurnResponse, usize)> {
    let prune_up_to = compute_prune_up_to(messages, prune);
    let mut seen_tool_results = 0usize;
    let mut pruned_count = 0usize;
    let mut serialized = Vec::with_capacity(messages.len());

    for msg in messages {
        match msg {
            ChatMessage::System(s) => {
                serialized.push(json!({ "role": "system", "content": s }));
            }
            ChatMessage::User(u) => {
                serialized.push(json!({ "role": "user", "content": u }));
            }
            ChatMessage::Assistant {
                text,
                reasoning_content,
                tool_calls,
            } => {
                let mut obj = if tool_calls.is_empty() {
                    json!({ "role": "assistant", "content": text })
                } else {
                    let calls: Vec<Value> = tool_calls
                        .iter()
                        .map(|tc| {
                            json!({
                                "id": tc.id,
                                "type": "function",
                                "function": {
                                    "name": tc.name,
                                    "arguments": serde_json::to_string(&tc.arguments).unwrap_or_else(|_| "{}".to_string()),
                                }
                            })
                        })
                        .collect();
                    let content = if text.is_empty() {
                        Value::Null
                    } else {
                        Value::String(text.clone())
                    };
                    json!({
                        "role": "assistant",
                        "content": content,
                        "tool_calls": calls,
                    })
                };
                if let Some(rc) = reasoning_content {
                    obj["reasoning_content"] = Value::String(rc.clone());
                } else if endpoint.requires_reasoning_content {
                    obj["reasoning_content"] = Value::String(String::new());
                }
                serialized.push(obj);
            }
            ChatMessage::ToolResult {
                call_id,
                name,
                output,
            } => {
                seen_tool_results += 1;
                let should_prune = seen_tool_results <= prune_up_to;
                let body = if should_prune && output.len() > 600 {
                    pruned_count += 1;
                    format!("[pruned prior tool output: {name}, {} bytes]", output.len())
                } else {
                    output.clone()
                };
                serialized.push(json!({
                    "role": "tool",
                    "tool_call_id": call_id,
                    "name": name,
                    "content": body,
                }));
            }
        }
    }

    let mut payload = json!({
        "model": endpoint.model,
        "messages": serialized,
        "tools": openai_tool_schemas(),
        "stream": false,
    });

    if let Some(eff) = effort {
        if endpoint.provider == "deepseek" {
            if eff == ReasoningEffort::None {
                payload["thinking"] = json!({ "type": "disabled" });
            }
        } else if eff != ReasoningEffort::None {
            let s = match eff {
                ReasoningEffort::None => "none",
                ReasoningEffort::Low => "low",
                ReasoningEffort::Medium => "medium",
                ReasoningEffort::High => "high",
            };
            payload["reasoning_effort"] = Value::String(s.to_string());
        }
    }

    let body = serde_json::to_vec(&payload).map_err(|e| Error::Json(e.to_string()))?;
    let auth = format!("Bearer {}", endpoint.api_key);
    let resp = http.post_json(&endpoint.url, &body, &[("Authorization", auth.as_str())])?;
    if !resp.is_success() {
        return Err(Error::Provider {
            status: resp.status,
            body: resp.text().unwrap_or("<non-utf8>").to_string(),
        });
    }

    let root: Value = serde_json::from_slice(&resp.body).map_err(|e| Error::Json(e.to_string()))?;
    let msg = root
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(|c| c.get("message"))
        .ok_or_else(|| Error::Json("missing choices[0].message".to_string()))?;

    let text = msg
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let reasoning_content = msg
        .get("reasoning_content")
        .and_then(Value::as_str)
        .map(String::from);

    let mut tool_calls = Vec::new();
    if let Some(calls) = msg.get("tool_calls").and_then(Value::as_array) {
        for tc in calls {
            let id = tc.get("id").and_then(Value::as_str).unwrap_or("call_0").to_string();
            let func = tc.get("function");
            let name = func
                .and_then(|f| f.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let raw_args = func
                .and_then(|f| f.get("arguments"))
                .and_then(Value::as_str)
                .unwrap_or("{}");
            let arguments = serde_json::from_str::<Value>(raw_args).unwrap_or_else(|_| json!({}));
            tool_calls.push(ToolCall { id, name, arguments });
        }
    }

    let usage = root.get("usage");
    let input_tokens = usage
        .and_then(|u| u.get("prompt_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_read_tokens = usage
        .and_then(|u| u.get("prompt_cache_hit_tokens"))
        .and_then(Value::as_u64)
        .or_else(|| {
            usage
                .and_then(|u| u.get("prompt_tokens_details"))
                .and_then(|d| d.get("cached_tokens"))
                .and_then(Value::as_u64)
        })
        .unwrap_or(0);
    let output_tokens = usage
        .and_then(|u| u.get("completion_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let total_tokens = usage
        .and_then(|u| u.get("total_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(input_tokens + output_tokens);

    Ok((
        TurnResponse {
            text,
            reasoning_content,
            tool_calls,
            input_tokens,
            cache_read_tokens,
            output_tokens,
            total_tokens,
        },
        pruned_count,
    ))
}

fn call_anthropic_messages(
    http: &HttpClient,
    endpoint: &ProviderEndpoint,
    messages: &[ChatMessage],
    _effort: Option<ReasoningEffort>,
    prune: PruneConfig,
) -> Result<(TurnResponse, usize)> {
    let prune_up_to = compute_prune_up_to(messages, prune);
    let mut seen_tool_results = 0usize;
    let mut pruned_count = 0usize;
    let mut system_text = String::new();
    let mut serialized = Vec::new();

    let mut i = 0;
    while i < messages.len() {
        match &messages[i] {
            ChatMessage::System(s) => {
                if !system_text.is_empty() {
                    system_text.push_str("\n\n");
                }
                system_text.push_str(s);
                i += 1;
            }
            ChatMessage::User(u) => {
                serialized.push(json!({ "role": "user", "content": u }));
                i += 1;
            }
            ChatMessage::Assistant {
                text, tool_calls, ..
            } => {
                let mut blocks = Vec::new();
                if !text.is_empty() {
                    blocks.push(json!({ "type": "text", "text": text }));
                }
                for tc in tool_calls {
                    blocks.push(json!({
                        "type": "tool_use",
                        "id": tc.id,
                        "name": tc.name,
                        "input": tc.arguments,
                    }));
                }
                serialized.push(json!({ "role": "assistant", "content": blocks }));
                i += 1;
            }
            ChatMessage::ToolResult { .. } => {
                let mut blocks = Vec::new();
                while let Some(ChatMessage::ToolResult {
                    call_id,
                    name,
                    output,
                }) = messages.get(i)
                {
                    seen_tool_results += 1;
                    let should_prune = seen_tool_results <= prune_up_to;
                    let body = if should_prune && output.len() > 600 {
                        pruned_count += 1;
                        format!("[pruned prior tool output: {name}, {} bytes]", output.len())
                    } else {
                        output.clone()
                    };
                    blocks.push(json!({
                        "type": "tool_result",
                        "tool_use_id": call_id,
                        "content": body,
                    }));
                    i += 1;
                }
                serialized.push(json!({ "role": "user", "content": blocks }));
            }
        }
    }

    let payload = json!({
        "model": endpoint.model,
        "max_tokens": 8192,
        "system": system_text,
        "messages": serialized,
        "tools": anthropic_tool_schemas(),
    });
    let body = serde_json::to_vec(&payload).map_err(|e| Error::Json(e.to_string()))?;
    let resp = http.post_json(
        &endpoint.url,
        &body,
        &[
            ("x-api-key", endpoint.api_key.as_str()),
            ("anthropic-version", "2023-06-01"),
        ],
    )?;
    if !resp.is_success() {
        return Err(Error::Provider {
            status: resp.status,
            body: resp.text().unwrap_or("<non-utf8>").to_string(),
        });
    }

    let root: Value = serde_json::from_slice(&resp.body).map_err(|e| Error::Json(e.to_string()))?;
    let mut text = String::new();
    let mut tool_calls = Vec::new();
    if let Some(blocks) = root.get("content").and_then(Value::as_array) {
        for block in blocks {
            match block.get("type").and_then(Value::as_str) {
                Some("text") => {
                    if let Some(t) = block.get("text").and_then(Value::as_str) {
                        text.push_str(t);
                    }
                }
                Some("tool_use") => {
                    let id = block.get("id").and_then(Value::as_str).unwrap_or("tu_0").to_string();
                    let name = block.get("name").and_then(Value::as_str).unwrap_or("").to_string();
                    let arguments = block.get("input").cloned().unwrap_or_else(|| json!({}));
                    tool_calls.push(ToolCall { id, name, arguments });
                }
                _ => {}
            }
        }
    }

    let usage = root.get("usage");
    let uncached_input_tokens = usage
        .and_then(|u| u.get("input_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_read_tokens = usage
        .and_then(|u| u.get("cache_read_input_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_creation_tokens = usage
        .and_then(|u| u.get("cache_creation_input_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    // Normalize Anthropic-wire input_tokens to total prompt input (matching OpenAI-wire)
    // so cache_read / input_tokens is always in 0..=100% and cost accounting is accurate.
    let input_tokens = uncached_input_tokens + cache_read_tokens + cache_creation_tokens;
    let output_tokens = usage
        .and_then(|u| u.get("output_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let total_tokens = input_tokens + output_tokens;

    Ok((
        TurnResponse {
            text,
            reasoning_content: None,
            tool_calls,
            input_tokens,
            cache_read_tokens,
            output_tokens,
            total_tokens,
        },
        pruned_count,
    ))
}
