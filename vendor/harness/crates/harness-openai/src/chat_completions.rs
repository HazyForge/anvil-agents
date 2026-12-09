//! OpenAI-compatible Chat Completions API (`/v1/chat/completions`) [`Model`] adapter.
//!
//! Designed for local OpenAI-compatible inference servers (Ollama, LM Studio, vLLM, llama.cpp)
//! as well as any third-party OpenAI-compatible gateway (OpenRouter, Groq, Together, etc.).
//! Supports function tool calling, optional structured JSON Schema (`JsonSchemaHook`), optional
//! multimodal image inputs (`META_IMAGE_DATA_URL`), and blank/no API keys for local servers.

use std::time::Duration;

use async_trait::async_trait;
use harness_core::error::{HarnessError, Result};
use harness_core::model::Model;
use harness_core::state::RunContext;
use harness_core::types::{
    Message, ModelRequest, ModelResponse, Role, StopReason, ToolCall, Usage,
};
use reqwest::{Client, redirect};
use serde_json::{Value, json};

use crate::{
    DEFAULT_MAX_RESPONSE_BYTES, DEFAULT_TIMEOUT, META_IMAGE_DATA_URL, META_JSON_SCHEMA,
    META_RESPONSE_MODEL, sanitize_error_snippet,
};

/// Default local Ollama OpenAI-compatible Chat Completions endpoint.
pub const DEFAULT_LOCAL_CHAT_COMPLETIONS_URL: &str =
    "http://127.0.0.1:11434/v1/chat/completions";

/// Fluent builder for [`OpenAiChatCompletionsModel`].
#[derive(Debug, Clone)]
pub struct OpenAiChatCompletionsBuilder {
    api_key: Option<String>,
    model: String,
    endpoint: String,
    timeout: Duration,
    max_response_bytes: usize,
}

impl OpenAiChatCompletionsBuilder {
    /// Set an optional bearer API key (omit or leave empty for local servers like Ollama).
    pub fn api_key(mut self, api_key: impl Into<String>) -> Self {
        let trimmed = api_key.into().trim().to_owned();
        self.api_key = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        };
        self
    }

    /// Override the `/v1/chat/completions` endpoint URL.
    pub fn endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.endpoint = endpoint.into();
        self
    }

    /// Override the per-request HTTP timeout.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Override the maximum accepted response body size in bytes.
    pub fn max_response_bytes(mut self, bytes: usize) -> Self {
        self.max_response_bytes = bytes;
        self
    }

    /// Validate settings and construct [`OpenAiChatCompletionsModel`].
    pub fn build(self) -> Result<OpenAiChatCompletionsModel> {
        if self.model.trim().is_empty() {
            return Err(HarnessError::Config("model must not be empty".into()));
        }
        if self.endpoint.trim().is_empty() {
            return Err(HarnessError::Config("endpoint must not be empty".into()));
        }
        let client = Client::builder()
            .timeout(self.timeout)
            .redirect(redirect::Policy::none())
            .build()
            .map_err(|e| HarnessError::Config(format!("failed to build HTTP client: {e}")))?;

        Ok(OpenAiChatCompletionsModel {
            client,
            api_key: self.api_key,
            model: self.model,
            endpoint: self.endpoint,
            max_response_bytes: self.max_response_bytes,
        })
    }
}

/// [`Model`] adapter speaking standard OpenAI `/v1/chat/completions` (Ollama, LM Studio, vLLM, etc.).
#[derive(Clone)]
pub struct OpenAiChatCompletionsModel {
    client: Client,
    api_key: Option<String>,
    model: String,
    endpoint: String,
    max_response_bytes: usize,
}

impl std::fmt::Debug for OpenAiChatCompletionsModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenAiChatCompletionsModel")
            .field("model", &self.model)
            .field("endpoint", &self.endpoint)
            .field("has_api_key", &self.api_key.is_some())
            .finish()
    }
}

impl OpenAiChatCompletionsModel {
    /// Start configuring an [`OpenAiChatCompletionsModel`] targeting `endpoint` and `model`.
    pub fn builder(endpoint: impl Into<String>, model: impl Into<String>) -> OpenAiChatCompletionsBuilder {
        OpenAiChatCompletionsBuilder {
            api_key: None,
            model: model.into(),
            endpoint: endpoint.into(),
            timeout: DEFAULT_TIMEOUT,
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
        }
    }

    /// Build the `/v1/chat/completions` JSON payload from a [`ModelRequest`].
    pub fn build_request_body(&self, request: &ModelRequest) -> Value {
        let mut messages: Vec<Value> = Vec::new();
        if let Some(ref sys) = request.system_prompt
            && !sys.trim().is_empty()
        {
            messages.push(json!({"role": "system", "content": sys}));
        }

        for msg in &request.messages {
            match msg.role {
                Role::System => {
                    messages.push(json!({"role": "system", "content": msg.content}));
                }
                Role::User => {
                    if let Some(image_url) = msg
                        .metadata
                        .get(META_IMAGE_DATA_URL)
                        .and_then(Value::as_str)
                    {
                        messages.push(json!({
                            "role": "user",
                            "content": [
                                {"type": "text", "text": msg.content},
                                {"type": "image_url", "image_url": {"url": image_url}}
                            ]
                        }));
                    } else {
                        messages.push(json!({"role": "user", "content": msg.content}));
                    }
                }
                Role::Assistant => {
                    let mut obj = serde_json::Map::new();
                    obj.insert("role".into(), Value::String("assistant".into()));
                    if !msg.content.is_empty() || msg.tool_calls.is_empty() {
                        obj.insert("content".into(), Value::String(msg.content.clone()));
                    } else {
                        obj.insert("content".into(), Value::Null);
                    }
                    if !msg.tool_calls.is_empty() {
                        let calls: Vec<Value> = msg
                            .tool_calls
                            .iter()
                            .map(|c| {
                                json!({
                                    "id": c.id,
                                    "type": "function",
                                    "function": {
                                        "name": c.name,
                                        "arguments": serde_json::to_string(&c.arguments)
                                            .unwrap_or_else(|_| "{}".into()),
                                    }
                                })
                            })
                            .collect();
                        obj.insert("tool_calls".into(), Value::Array(calls));
                    }
                    messages.push(Value::Object(obj));
                }
                Role::Tool => {
                    if let Some(ref call_id) = msg.tool_call_id {
                        messages.push(json!({
                            "role": "tool",
                            "tool_call_id": call_id,
                            "content": msg.content,
                        }));
                    }
                }
            }
        }

        let mut body = json!({
            "model": self.model,
            "messages": messages,
            "stream": false,
        });
        if let Some(obj) = body.as_object_mut() {
            if !request.tools.is_empty() {
                let tools: Vec<Value> = request
                    .tools
                    .iter()
                    .map(|t| {
                        json!({
                            "type": "function",
                            "function": {
                                "name": t.name,
                                "description": t.description,
                                "parameters": t.parameters,
                            }
                        })
                    })
                    .collect();
                obj.insert("tools".into(), Value::Array(tools));
            }
            if let Some(schema_cfg) = request.metadata.get(META_JSON_SCHEMA)
                && let (Some(name), Some(schema)) = (
                    schema_cfg.get("name").and_then(Value::as_str),
                    schema_cfg.get("schema"),
                )
            {
                obj.insert(
                    "response_format".into(),
                    json!({
                        "type": "json_schema",
                        "json_schema": {
                            "name": name,
                            "strict": true,
                            "schema": schema,
                        }
                    }),
                );
            }
        }
        body
    }
}

#[async_trait]
impl Model for OpenAiChatCompletionsModel {
    fn name(&self) -> &str {
        &self.model
    }

    async fn complete(&self, request: ModelRequest, _ctx: &RunContext) -> Result<ModelResponse> {
        let body = self.build_request_body(&request);
        let mut req = self.client.post(&self.endpoint).json(&body);
        if let Some(ref key) = self.api_key {
            req = req.bearer_auth(key);
        }

        let resp = req.send().await.map_err(|e| {
            HarnessError::Model(format!("OpenAI-compatible request failed: {e}"))
        })?;
        let status = resp.status();
        let bytes = resp.bytes().await.map_err(|e| {
            HarnessError::Model(format!("failed reading OpenAI-compatible response: {e}"))
        })?;
        if bytes.len() > self.max_response_bytes {
            return Err(HarnessError::Model(
                "OpenAI-compatible response exceeded configured size limit".into(),
            ));
        }
        if !status.is_success() {
            let snippet = sanitize_error_snippet(&bytes);
            return Err(HarnessError::Model(format!(
                "OpenAI-compatible server returned HTTP {}: {snippet}",
                status.as_u16()
            )));
        }

        let parsed: Value = serde_json::from_slice(&bytes).map_err(|e| {
            HarnessError::Model(format!("OpenAI-compatible response was not valid JSON: {e}"))
        })?;
        let returned_model = parsed
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or(&self.model)
            .to_owned();
        let usage = parsed.get("usage").map(|u| Usage {
            input_tokens: u
                .get("prompt_tokens")
                .or_else(|| u.get("input_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0),
            output_tokens: u
                .get("completion_tokens")
                .or_else(|| u.get("output_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0),
        });

        let choice_msg = parsed
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(|c| c.get("message"));

        let text = choice_msg
            .and_then(|m| m.get("content"))
            .and_then(|c| match c {
                Value::String(s) => Some(s.clone()),
                Value::Array(parts) => {
                    let joined: String = parts
                        .iter()
                        .filter_map(|p| p.get("text").and_then(Value::as_str))
                        .collect();
                    if joined.is_empty() { None } else { Some(joined) }
                }
                _ => None,
            })
            .unwrap_or_default();

        let mut calls = Vec::new();
        if let Some(raw_calls) = choice_msg
            .and_then(|m| m.get("tool_calls"))
            .and_then(Value::as_array)
        {
            for (idx, tc) in raw_calls.iter().enumerate() {
                let id = tc
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("call_{idx}"));
                let Some(func) = tc.get("function") else {
                    continue;
                };
                let Some(name) = func.get("name").and_then(Value::as_str) else {
                    continue;
                };
                let arguments = match func.get("arguments") {
                    Some(Value::String(raw)) => {
                        serde_json::from_str::<Value>(raw).unwrap_or_else(|_| json!({}))
                    }
                    Some(obj @ Value::Object(_)) => obj.clone(),
                    _ => json!({}),
                };
                calls.push(ToolCall {
                    id,
                    name: name.to_owned(),
                    arguments,
                });
            }
        }

        let mut message = if calls.is_empty() {
            Message::assistant(text)
        } else {
            Message::assistant_with_tool_calls(text, calls)
        };
        message = message.with_metadata(META_RESPONSE_MODEL, Value::String(returned_model));

        let stop_reason = if message.tool_calls.is_empty() {
            StopReason::EndTurn
        } else {
            StopReason::ToolUse
        };
        Ok(ModelResponse {
            message,
            stop_reason,
            usage,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use harness_core::types::ToolSpec;

    #[test]
    fn chat_completions_request_encodes_system_tools_and_json_schema() {
        let model = OpenAiChatCompletionsModel::builder(
            DEFAULT_LOCAL_CHAT_COMPLETIONS_URL,
            "qwen2.5-coder:7b",
        )
        .build()
        .unwrap();

        let mut req = ModelRequest {
            system_prompt: Some("You are concise.".into()),
            messages: vec![Message::user("hi")],
            tools: vec![ToolSpec::new(
                "ping",
                "Ping a host",
                json!({"type": "object", "properties": {}}),
            )],
            metadata: Default::default(),
        };
        req.metadata.insert(
            META_JSON_SCHEMA.into(),
            json!({
                "name": "reply",
                "schema": {"type": "object"}
            }),
        );

        let body = model.build_request_body(&req);
        assert_eq!(body["model"], "qwen2.5-coder:7b");
        assert_eq!(body["stream"], false);
        assert_eq!(body["messages"][0]["role"], "system");
        assert_eq!(body["messages"][1]["role"], "user");
        assert_eq!(body["tools"][0]["function"]["name"], "ping");
        assert_eq!(body["response_format"]["json_schema"]["name"], "reply");
    }
}
